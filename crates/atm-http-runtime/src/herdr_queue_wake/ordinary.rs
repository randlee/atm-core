//! Bounded ordinary-mail handoff for one observed idle episode.
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use atm_core::boundary::{
    LocalSteerTarget, MemberKey, NudgeClaim, PendingNudgeStore, PostSendBuiltInTarget,
    QueueClaimBatch,
};

use super::{
    CandidateTarget, HerdrCandidate, HerdrQueueWakePump, HerdrQueueWakeStats, MemberObservation,
    ReleasePendingOnDrop, herdr_request_deadline, still_idle,
};
use atm_core::protocol::RuntimeMemberState;
use sc_error::Error;

#[derive(Default)]
pub(super) struct Episode {
    pub(super) generation: u64,
    pub(super) notified: bool,
}

pub(super) struct MemberFlight {
    members: Arc<Mutex<HashSet<MemberKey>>>,
    member: MemberKey,
}
impl MemberFlight {
    fn begin(members: &Arc<Mutex<HashSet<MemberKey>>>, member: &MemberKey) -> Option<Self> {
        let mut active = members.lock().unwrap_or_else(|p| p.into_inner());
        if !active.insert(member.clone()) {
            return None;
        }
        Some(Self {
            members: Arc::clone(members),
            member: member.clone(),
        })
    }
}
impl Drop for MemberFlight {
    fn drop(&mut self) {
        self.members
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.member);
    }
}

impl HerdrQueueWakePump {
    /// Records Active synchronously; other observations drain through the shared handoff.
    pub fn drain_member<'a>(
        &'a self,
        member: &'a MemberKey,
        observation: Option<RuntimeMemberState>,
    ) -> impl std::future::Future<Output = Result<bool, Error>> + Send + 'a {
        if observation == Some(RuntimeMemberState::Active) {
            self.observe_queue_activity(&[MemberObservation {
                member: member.clone(),
                state: RuntimeMemberState::Active,
                state_changed_at: None,
            }]);
        }
        async move {
            if observation == Some(RuntimeMemberState::Active)
                || !still_idle(&self.service_runtime, member)
            {
                return Ok(false);
            }
            let store = self.service_runtime.pending_nudge_store()?;
            let mut stats = HerdrQueueWakeStats::default();
            let observations = [MemberObservation {
                member: member.clone(),
                state: RuntimeMemberState::Idle,
                state_changed_at: None,
            }];
            let tasks = self.prepare_task_pass(&mut stats, &observations).await;
            let count = tasks.as_ref().map_or(0, |tasks| tasks.task_count(member));
            let candidate = HerdrCandidate {
                key: member.clone(),
                pending: true,
                target: CandidateTarget::RosterOnly,
            };
            let prompted = self
                .process_candidate(&store, &candidate, count, &mut stats)
                .await
                .is_some();
            if stats.released > 0 || stats.breaker_open > 0 {
                return Err(atm_error::from_code_with_defaults(
                    atm_error::ATM_INTERNAL_ERROR,
                    "queue handoff was not accepted",
                ));
            }
            Ok(prompted)
        }
    }

    pub(super) fn release_guard(
        &self,
        store: &Arc<dyn PendingNudgeStore + Send + Sync>,
        member: &MemberKey,
        claim: &NudgeClaim,
        batch: Option<QueueClaimBatch>,
    ) -> ReleasePendingOnDrop {
        self.service_runtime
            .set_roster_herdr_wake_pending(member.team(), member.agent(), true);
        let guard = ReleasePendingOnDrop::new(
            Arc::clone(store),
            member.clone(),
            match batch {
                Some(batch) => super::release_guard::PendingClaim::Batch(claim.clone(), batch),
                None => super::release_guard::PendingClaim::Single(claim.clone()),
            },
            Arc::clone(&self.release_streaks),
            self.service_runtime.clone(),
            Arc::clone(&self.release_handles),
            self.blocking_bridge.clone(),
        );
        #[cfg(feature = "test-support")]
        let guard = {
            let mut guard = guard;
            guard.set_release_test_hook(self.release_test_hook.clone());
            guard
        };
        guard
    }

    pub(super) fn begin_member(&self, member: &MemberKey) -> Option<(MemberFlight, bool, u64)> {
        let flight = MemberFlight::begin(&self.in_flight_members, member)?;
        let mut episodes = self
            .notified_episodes
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let episode = episodes.entry(member.clone()).or_default();
        Some((flight, episode.notified, episode.generation))
    }

    pub(super) async fn lease_ordinary(
        &self,
        store: &Arc<dyn PendingNudgeStore + Send + Sync>,
        member: &MemberKey,
    ) -> Option<QueueClaimBatch> {
        let now = (self.clock)();
        let lease_until = atm_core::boundary::next_reminder_due(now);
        self.blocking_bridge
            .run(herdr_request_deadline(), {
                let store = Arc::clone(store);
                let member = member.clone();
                move || store.lease_ordinary_batch(&member, now, lease_until)
            })
            .await
            .ok()
            .flatten()
    }

    pub(super) async fn claim_member(
        &self,
        store: &Arc<dyn PendingNudgeStore + Send + Sync>,
        member: &MemberKey,
    ) -> Option<NudgeClaim> {
        let now = (self.clock)();
        self.blocking_bridge
            .run(herdr_request_deadline(), {
                let store = Arc::clone(store);
                let member = member.clone();
                move || store.claim_special_pending(&member, now)
            })
            .await
            .ok()
            .flatten()
    }
}

pub(super) fn set_inbox_prompt(
    target: &mut PostSendBuiltInTarget,
    unread: usize,
    pending_ack: usize,
    tasks: usize,
) {
    let task_action = if tasks > 0 {
        "  <action>atm task list</action>\n"
    } else {
        ""
    };
    let tasks = if tasks > 0 {
        format!(", {tasks} tasks")
    } else {
        String::new()
    };
    let read_action = if unread > 0 {
        "  <action>atm read --unread</action>\n"
    } else {
        ""
    };
    let ack_action = if pending_ack > 0 {
        "  <action>atm read --pending-ack</action>\n"
    } else {
        ""
    };
    let body = format!(
        "<atm>\n  <description>{unread} unread messages{tasks}, {pending_ack} pending acknowledgements</description>\n{read_action}{ack_action}{task_action}  <console announce=\"concise\" pause=\"false\"/>\n</atm>"
    );
    match target {
        PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Herdr(target)) => {
            target.rendered_nudge = body
        }
        PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Tmux(target)) => {
            target.rendered_nudge = body
        }
        PostSendBuiltInTarget::Graft(target) => target.rendered_nudge = body,
        PostSendBuiltInTarget::QueuePull(target) => target.body = body,
    }
}
