//! Task-reminder and escalation pass for the Herdr queue wake pump.

use sc_error::Error;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use atm_core::boundary::{
    AsyncTaskLedgerReader, MemberKey, ReadDeadline, ReminderOutcome,
    TASK_CONSECUTIVE_REFUSAL_THRESHOLD, TaskRow,
};

use atm_core::nudge_dispatch::build_task_reminder_dispatch;
use atm_core::protocol::RuntimeMemberState;
use atm_core::types::{IsoTimestamp, TaskId};
use atm_herdr::{AgentSnapshot, HerdrAgentStatus};

use crate::herdr_task_disposition::{TaskDisposition, dispose, escalation_due};

use super::{
    CandidateTarget, HERDR_MAX_PROMPTS_PER_TICK, HERDR_REQUEST_BUDGET, HerdrCandidate,
    HerdrQueueWakePump, HerdrQueueWakeStats, MemberObservation, herdr_request_deadline,
};

pub(super) fn runtime_state(status: HerdrAgentStatus) -> RuntimeMemberState {
    match status {
        HerdrAgentStatus::Idle | HerdrAgentStatus::Done => RuntimeMemberState::Idle,
        HerdrAgentStatus::Working => RuntimeMemberState::Active,
        HerdrAgentStatus::Blocked => RuntimeMemberState::Blocked,
        HerdrAgentStatus::Unknown => RuntimeMemberState::Unknown,
    }
}

pub(crate) fn member_escalation_activity(
    observation: &atm_core::protocol::RosterRuntimeObservation,
) -> (RuntimeMemberState, Option<IsoTimestamp>) {
    if atm_core::protocol::member_launch(
        &observation.harness_sessions.sessions,
        observation.herdr_status.is_some(),
    ) == atm_core::protocol::LaunchKind::Herdr
        && let Some(since) = atm_core::doctor::herdr_absence_episode(observation.herdr_status)
    {
        (RuntimeMemberState::Offline, Some(since))
    } else {
        super::member_activity(observation)
    }
}

pub(super) fn observe_escalation_episode_if_eligible(
    escalation_state: &crate::herdr_escalation::EscalationState,
    member: &atm_core::boundary::MemberKey,
    state: RuntimeMemberState,
    state_changed_at: Option<IsoTimestamp>,
    has_open_task: bool,
) -> bool {
    let is_episode_state = matches!(
        state,
        RuntimeMemberState::Blocked | RuntimeMemberState::Offline
    );
    if is_episode_state && !has_open_task {
        return false;
    }
    escalation_state.observe(
        member,
        state,
        state_changed_at,
        crate::herdr_escalation::EpisodeObservation::Transition,
    )
}

pub(super) struct PreparedTaskPass {
    reader: Arc<dyn AsyncTaskLedgerReader + Send + Sync>,
    task_store: Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
    /// Every open task per member, in queue order. The first row is the
    /// member's bookkeeping head; the whole list is named in one nudge.
    open: HashMap<MemberKey, Vec<TaskRow>>,
}

impl HerdrQueueWakePump {
    pub(super) fn observe_queue_activity(&self, candidates: &[MemberObservation]) {
        let mut episodes = self
            .notified_episodes
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        for candidate in candidates {
            if candidate.state == RuntimeMemberState::Active {
                let episode = episodes.entry(candidate.member.clone()).or_default();
                episode.generation = episode.generation.saturating_add(1);
                episode.notified = false;
            }
        }
    }

    pub(super) async fn prepare_task_pass(
        &self,
        stats: &mut HerdrQueueWakeStats,
        candidates: &[MemberObservation],
    ) -> Option<PreparedTaskPass> {
        let (reader, task_store) = self.task_capabilities(stats)?;
        self.note_task_step_availability(true, None);
        let open = self.open_tasks_by_member(reader.as_ref(), candidates).await;
        Some(PreparedTaskPass {
            reader,
            task_store,
            open,
        })
    }

    pub(super) async fn remind_open_tasks(
        &self,
        prepared: PreparedTaskPass,
        candidates: Vec<MemberObservation>,
        open_mail: &HashSet<MemberKey>,
        stats: &mut HerdrQueueWakeStats,
    ) {
        let now = (self.clock)();
        for candidate in candidates {
            self.process_task_candidate(
                prepared.reader.as_ref(),
                &prepared.task_store,
                &prepared.open,
                candidate,
                open_mail,
                now,
                stats,
            )
            .await;
        }
    }

    pub(super) fn collect_idle_members(
        &self,
        agents: Vec<AgentSnapshot>,
        members: Vec<HerdrCandidate>,
        observed_at: IsoTimestamp,
        stats: &mut HerdrQueueWakeStats,
        eligible: &mut Vec<HerdrCandidate>,
        task_candidates: &mut Vec<MemberObservation>,
    ) {
        let snapshots: HashMap<&str, &AgentSnapshot> = agents
            .iter()
            .filter_map(|snapshot| snapshot.name.as_deref().map(|name| (name, snapshot)))
            .collect();
        let accepted = self.apply_herdr_observations(&snapshots, &members, observed_at);
        for member in members {
            let CandidateTarget::Herdr(target) = &member.target else {
                continue;
            };
            if !snapshots.contains_key(target.agent.as_str()) && member.pending {
                stats.not_present += 1;
                tracing::info!(
                    event = "herdr_queue_poll_outcome",
                    member = %member.key,
                    herdr_agent = %target.agent,
                    queue_kind = atm_core::boundary::NudgeKind::Queue.as_str(),
                    outcome = "held_target_not_present",
                    "Herdr queue target was absent from the poll result"
                );
            }
            if !snapshots.contains_key(target.agent.as_str()) {
                let Some(record) = accepted.get(&member.key) else {
                    continue;
                };
                let herdr_launch = atm_core::protocol::member_launch(
                    &record.harness_sessions.sessions,
                    record.herdr_status.is_some(),
                ) == atm_core::protocol::LaunchKind::Herdr;
                let changed_at = herdr_launch
                    .then(|| atm_core::doctor::herdr_absence_episode(record.herdr_status))
                    .flatten();
                let (state, changed_at) = if let Some(since) = changed_at {
                    (RuntimeMemberState::Offline, Some(since))
                } else if herdr_launch {
                    (RuntimeMemberState::Unknown, None)
                } else {
                    super::member_activity(record)
                };
                task_candidates.push(MemberObservation {
                    member: member.key.clone(),
                    state,
                    state_changed_at: changed_at,
                });
                continue;
            }
            let Some(observation) = accepted.get(&member.key) else {
                continue;
            };
            let (state, changed_at) = super::member_activity(observation);
            let observation = MemberObservation {
                member: member.key.clone(),
                state,
                state_changed_at: changed_at,
            };
            let idle = observation.state == RuntimeMemberState::Idle;
            task_candidates.push(observation);
            if member.pending && idle {
                stats.idle_members += 1;
                eligible.push(member);
            }
        }
    }

    fn task_capabilities(
        &self,
        stats: &mut HerdrQueueWakeStats,
    ) -> Option<(
        Arc<dyn AsyncTaskLedgerReader + Send + Sync>,
        Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
    )> {
        let reader = match self.service_runtime.async_task_ledger_reader() {
            Ok(reader) => reader,
            Err(error) => {
                stats.task_step_skipped = true;
                self.note_task_step_availability(false, Some(&error));
                return None;
            }
        };
        let task_store = match self.service_runtime.task_store() {
            Ok(store) => store,
            Err(error) => {
                stats.task_step_skipped = true;
                self.note_task_step_availability(false, Some(&error));
                return None;
            }
        };
        Some((reader, task_store))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the disposition boundary keeps each durable input explicit"
    )]
    async fn process_task_candidate(
        &self,
        reader: &(dyn AsyncTaskLedgerReader + Send + Sync),
        task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
        open: &HashMap<MemberKey, Vec<TaskRow>>,
        candidate: MemberObservation,
        open_mail: &HashSet<MemberKey>,
        now: IsoTimestamp,
        stats: &mut HerdrQueueWakeStats,
    ) {
        let member_open = open.get(&candidate.member).map_or(&[][..], Vec::as_slice);
        let head = member_open.first();
        let mail_pending = open_mail.contains(&candidate.member);
        let active_since = candidate.state_changed_at;
        // A dormant Blocked/Offline member is not an escalation episode. In
        // particular, do not consume its episode marker: a task assigned
        // while that same outage persists must still produce one escalation.
        // Non-episode states continue through `observe` so recovery clears a
        // previously reported episode.
        let new_episode = observe_escalation_episode_if_eligible(
            &self.escalation_state,
            &candidate.member,
            candidate.state,
            candidate.state_changed_at,
            head.is_some(),
        );
        let refusal_count = if candidate.state == RuntimeMemberState::Idle && head.is_some() {
            let Some(count) = self
                .refusal_check(reader, task_store, &candidate.member, head, stats)
                .await
            else {
                return;
            };
            count
        } else {
            0
        };
        let disposition = dispose(
            mail_pending,
            candidate.state,
            head,
            now,
            active_since,
            new_episode,
            refusal_count,
        );
        self.apply_task_disposition(
            task_store,
            reader,
            member_open,
            candidate,
            now,
            stats,
            disposition,
        )
        .await;
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the disposition boundary keeps each durable input explicit"
    )]
    async fn apply_task_disposition(
        &self,
        task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
        reader: &(dyn AsyncTaskLedgerReader + Send + Sync),
        open: &[TaskRow],
        candidate: MemberObservation,
        now: IsoTimestamp,
        stats: &mut HerdrQueueWakeStats,
        disposition: TaskDisposition,
    ) {
        let head = open.first();
        match disposition {
            TaskDisposition::EscalateEpisode(kind) => {
                crate::herdr_queue_wake_escalation::escalate_episode(
                    self,
                    task_store,
                    &candidate.member,
                    &head
                        .expect("episode escalation requires an open task")
                        .task_id,
                    kind,
                    candidate.state_changed_at.unwrap_or(now),
                    stats,
                )
                .await;
            }
            TaskDisposition::EscalateStalled => {
                if let Some(row) = head {
                    crate::herdr_queue_wake_escalation::escalate_stalled_task(
                        self, reader, task_store, row, now, stats,
                    )
                    .await;
                }
            }
            TaskDisposition::Nudge => {
                if stats.prompted < HERDR_MAX_PROMPTS_PER_TICK && head.is_some() {
                    self.emit_task_reminder(task_store, candidate, open, now, stats)
                        .await;
                }
            }
            TaskDisposition::ResetReminders => {
                if let Some(row) = head {
                    self.reset_task_reminders(task_store, &candidate.member, row, now)
                        .await;
                }
            }
            TaskDisposition::Hold(_) => {}
        }
    }

    async fn refusal_run(
        &self,
        reader: &(dyn AsyncTaskLedgerReader + Send + Sync),
        member: &MemberKey,
    ) -> Result<(u32, Option<IsoTimestamp>), Error> {
        let deadline = ReadDeadline::new(HERDR_REQUEST_BUDGET)?;
        reader
            .refusal_run(member.team().clone(), member.agent().clone(), deadline)
            .await
            .map(|run| (run.count, run.started_at))
            .map_err(Into::into)
    }

    /// Reads the member's refusal run and escalates it once it reaches the
    /// threshold. `None` holds the disposition because the history is unreadable.
    async fn refusal_check(
        &self,
        reader: &(dyn AsyncTaskLedgerReader + Send + Sync),
        task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
        member: &MemberKey,
        source_task: Option<&TaskRow>,
        stats: &mut HerdrQueueWakeStats,
    ) -> Option<u32> {
        let (refusal_count, refusal_started_at) = match self.refusal_run(reader, member).await {
            Ok(run) => run,
            Err(error) => {
                tracing::warn!(
                    subsystem = "herdr_queue_wake",
                    action = "refusal_history_read",
                    outcome = "failed",
                    member = %member,
                    error = %atm_error::render(&error),
                    "Task disposition held because refusal history is unavailable"
                );
                return None;
            }
        };
        if refusal_count >= TASK_CONSECUTIVE_REFUSAL_THRESHOLD
            && let (Some(since), Some(source_task)) = (refusal_started_at, source_task)
        {
            crate::herdr_queue_wake_escalation::escalate_refusals(
                self,
                task_store,
                member,
                source_task,
                since,
                stats,
            )
            .await;
        }
        Some(refusal_count)
    }

    async fn open_tasks_by_member(
        &self,
        reader: &dyn AsyncTaskLedgerReader,
        candidates: &[MemberObservation],
    ) -> HashMap<MemberKey, Vec<TaskRow>> {
        let teams: HashSet<_> = candidates
            .iter()
            .map(|candidate| candidate.member.team().clone())
            .collect();
        let mut open: HashMap<MemberKey, Vec<TaskRow>> = HashMap::new();
        let deadline = match ReadDeadline::new(HERDR_REQUEST_BUDGET) {
            Ok(deadline) => deadline,
            Err(error) => {
                tracing::warn!(subsystem = "herdr_queue_wake", action = "task_reminder_read", outcome = "deadline_invalid", error = %atm_error::render(&error), "Herdr task reminder read skipped");
                return open;
            }
        };
        for team in teams {
            match reader.open_tasks_for_team(team.clone(), deadline).await {
                Ok(rows) => {
                    for row in rows {
                        open.entry(MemberKey::new(team.clone(), row.assignee.clone()))
                            .or_default()
                            .push(row);
                    }
                }
                Err(error) => {
                    tracing::warn!(subsystem = "herdr_queue_wake", action = "task_reminder_read", outcome = "failed", error = %error, team = %team, "Herdr open-task read failed");
                }
            }
        }
        open
    }

    async fn emit_task_reminder(
        &self,
        task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
        candidate: MemberObservation,
        open: &[TaskRow],
        now: IsoTimestamp,
        stats: &mut HerdrQueueWakeStats,
    ) {
        let Some(row) = open.first().cloned() else {
            return;
        };
        let context = (task_store, &candidate.member);
        let runtime = self.service_runtime.clone();
        let member = candidate.member.clone();
        let row_for_dispatch = row.clone();
        let open_tasks: Vec<TaskId> = open.iter().map(|task| task.task_id.clone()).collect();
        let dispatch = self
            .blocking_bridge
            .run(herdr_request_deadline(), move || {
                build_task_reminder_dispatch(&runtime, &member, &row_for_dispatch, &open_tasks)
            })
            .await;
        let dispatch = match dispatch {
            Ok(Some(dispatch)) => dispatch,
            Ok(None) => {
                tracing::warn!(subsystem = "herdr_queue_wake", action = "task_reminder_dispatch", outcome = "no_delivery_channel", member = %candidate.member, "Task reminder held because the member has no delivery channel");
                return;
            }
            Err(error) => {
                tracing::warn!(subsystem = "herdr_queue_wake", action = "task_reminder_render", outcome = "unrenderable", error = %atm_error::render(&error), member = %candidate.member, "Herdr task reminder could not render");
                self.record_task_outcome(context, &row, now, ReminderOutcome::Unrenderable, stats)
                    .await;
                return;
            }
        };
        if !super::still_idle(&self.service_runtime, &candidate.member) {
            tracing::info!(
                event = "herdr_queue_poll_outcome",
                member = %candidate.member,
                outcome = "reminder_held_not_idle",
                "Herdr task reminder skipped after the live idle recheck"
            );
            return;
        }
        let Some(emitter) = self.selector.select_emitter(&dispatch) else {
            tracing::info!(event = "herdr_queue_poll_outcome", member = %candidate.member, outcome = "reminder_target_not_present", "Herdr task reminder selector returned no emitter");
            return;
        };
        match emitter
            .emit_received_message(dispatch.clone(), herdr_request_deadline())
            .await
        {
            Ok(_) => {
                self.record_task_outcome(context, &row, now, ReminderOutcome::Emitted, stats)
                    .await;
                crate::prompt_handoff_record::record_prompt_handoff(
                    &self.blocking_bridge,
                    herdr_request_deadline(),
                    Ok(Arc::clone(task_store)),
                    &dispatch,
                    atm_core::boundary::PromptTrigger::TaskPass,
                    now,
                    &self.task_telemetry,
                )
                .await;
            }
            Err(error) if error.code() == atm_error::ATM_HERDR_UNAVAILABLE => {
                stats.breaker_open += 1
            }
            Err(error) => {
                stats.task_reminders_failed += 1;
                tracing::warn!(subsystem = "herdr_queue_wake", action = "task_reminder_emit", outcome = "failed", error = %atm_error::render(&error), error_code = ?error.code(), member = %candidate.member, "Herdr task reminder emission failed")
            }
        }
    }

    async fn record_task_outcome(
        &self,
        context: (
            &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
            &MemberKey,
        ),
        row: &TaskRow,
        now: IsoTimestamp,
        outcome: ReminderOutcome,
        stats: &mut HerdrQueueWakeStats,
    ) {
        if let Err(error) = self
            .write_reminder(context.0, context.1, row, now, Some(outcome))
            .await
        {
            tracing::warn!(subsystem = "herdr_queue_wake", action = "task_reminder_record", outcome = "failed", error = %atm_error::render(&error), member = %context.1, task_id = %row.task_id, "Herdr task reminder bookkeeping failed");
        }
        match outcome {
            ReminderOutcome::Emitted => {
                stats.prompted += 1;
                stats.task_reminders += 1;
            }
            ReminderOutcome::Unrenderable => stats.task_reminders_unrenderable += 1,
            // Retained for decoding durable pre-BA.3 reminder rows; this
            // runtime no longer produces a blocked reminder outcome.
            ReminderOutcome::Blocked => {}
        }
    }

    /// Resets an open task's reminder budget after the assignee has been
    /// observed continuously active for at least one reminder interval. The
    /// budget counts from the assignee's last observed activity, not from
    /// task start.
    async fn reset_task_reminders(
        &self,
        task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
        member: &MemberKey,
        row: &TaskRow,
        now: IsoTimestamp,
    ) {
        match self
            .write_reminder(task_store, member, row, now, None)
            .await
        {
            Ok(_) => {
                tracing::info!(
                    subsystem = "herdr_queue_wake",
                    action = "task_reminder_reset",
                    outcome = "reset",
                    member = %member,
                    task_id = %row.task_id,
                    "Herdr task reminder budget reset after sustained assignee activity"
                );
            }
            Err(error) => {
                tracing::warn!(
                    subsystem = "herdr_queue_wake",
                    action = "task_reminder_reset",
                    outcome = "failed",
                    error = %atm_error::render(&error),
                    member = %member,
                    task_id = %row.task_id,
                    "Herdr task reminder reset bookkeeping failed"
                );
            }
        }
    }

    async fn write_reminder(
        &self,
        store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
        member: &MemberKey,
        row: &TaskRow,
        now: IsoTimestamp,
        outcome: Option<ReminderOutcome>,
    ) -> Result<TaskRow, Error> {
        let store = Arc::clone(store);
        let member = member.clone();
        let task_id = row.task_id.clone();
        let record = self
            .blocking_bridge
            .run(herdr_request_deadline(), move || match outcome {
                Some(outcome) => store.record_reminder(&member, &task_id, now, outcome),
                None => store.reset_reminders(&member, &task_id, now),
            })
            .await?;
        crate::task_telemetry::project_task_events(
            &self.task_telemetry,
            std::slice::from_ref(&record.event),
        );
        Ok(record.row)
    }

    fn note_task_step_availability(&self, available: bool, error: Option<&Error>) {
        let mut previous = self
            .task_step_available
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *previous == Some(available) {
            return;
        }
        *previous = Some(available);
        if available {
            tracing::info!(
                subsystem = "herdr_queue_wake",
                action = "task_store_resolve",
                outcome = "available",
                "Herdr task reminder step available"
            );
        } else {
            tracing::warn!(
                subsystem = "herdr_queue_wake",
                action = "task_store_resolve",
                outcome = "unavailable",
                error = ?error,
                "Herdr task reminder step skipped: task store unavailable"
            );
        }
    }
}

impl PreparedTaskPass {
    pub(super) fn task_count(&self, member: &MemberKey) -> usize {
        self.open.get(member).map_or(0, Vec::len)
    }

    /// Whether queue draining may proceed this tick for `member`'s pending
    /// mail. This mirrors [`dispose`]'s `EscalateStalled` trigger: draining is
    /// held only in the tick where a stall escalation is about to fire, not
    /// for the whole time a task remains open.
    pub(super) fn queue_drain_allowed(&self, member: &MemberKey) -> bool {
        self.open
            .get(member)
            .and_then(|rows| rows.first())
            .is_none_or(|head| !escalation_due(head))
    }
}
