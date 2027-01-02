use sc_error::Error;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::router_support::BoundedBlockingBridge;
use atm_core::LocalServiceRuntime;
use atm_core::boundary::{MemberKey, PendingNudgeStore, QueueBatchResolution, QueueClaimBatch};
use atm_core::types::IsoTimestamp;
use tokio::task::JoinHandle;

use super::{HERDR_MAX_CONSECUTIVE_RELEASES, herdr_request_deadline};

pub(crate) enum PendingClaim {
    Single(atm_core::boundary::NudgeClaim),
    Batch(atm_core::boundary::NudgeClaim, QueueClaimBatch),
}

pub(crate) struct ReleasePendingOnDrop {
    store: Arc<dyn PendingNudgeStore + Send + Sync>,
    member: MemberKey,
    claim: atm_core::boundary::NudgeClaim,
    batch: Option<QueueClaimBatch>,
    release_streaks: Arc<Mutex<HashMap<MemberKey, u32>>>,
    release_handles: Arc<Mutex<Vec<JoinHandle<()>>>>,
    blocking_bridge: BoundedBlockingBridge,
    #[cfg(feature = "test-support")]
    release_test_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    release_test_gate: Option<Arc<crate::herdr_queue_wake_test_gates::BlockingGate>>,
    #[cfg(test)]
    release_test_deadline: Option<atm_core::api::RequestDeadline>,
    /// Clears the member's ephemeral Herdr wake-pending roster flag when this
    /// claim attempt concludes (success, requeue, or release), regardless of
    /// which exit path was taken. Set alongside claiming a pending nudge in
    /// [`HerdrQueueWakePump::process_candidate`]; this is the real production
    /// transition the ephemeral roster state exists to track (FTQ-AW finding
    /// 4 on PR #1240 -- previously this state had no production caller).
    service_runtime: LocalServiceRuntime,
    armed: bool,
}

impl ReleasePendingOnDrop {
    pub(crate) fn new(
        store: Arc<dyn PendingNudgeStore + Send + Sync>,
        member: MemberKey,
        pending: PendingClaim,
        release_streaks: Arc<Mutex<HashMap<MemberKey, u32>>>,
        service_runtime: LocalServiceRuntime,
        release_handles: Arc<Mutex<Vec<JoinHandle<()>>>>,
        blocking_bridge: BoundedBlockingBridge,
    ) -> Self {
        let (claim, batch) = match pending {
            PendingClaim::Single(claim) => (claim, None),
            PendingClaim::Batch(claim, batch) => (claim, Some(batch)),
        };
        Self {
            store,
            member,
            claim,
            batch,
            release_streaks,
            release_handles,
            blocking_bridge,
            #[cfg(feature = "test-support")]
            release_test_hook: None,
            #[cfg(test)]
            release_test_gate: None,
            #[cfg(test)]
            release_test_deadline: None,
            service_runtime,
            armed: true,
        }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn set_release_test_hook(&mut self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.release_test_hook = hook;
    }

    #[cfg(test)]
    pub(crate) fn with_release_test_gate(
        mut self,
        gate: Arc<crate::herdr_queue_wake_test_gates::BlockingGate>,
    ) -> Self {
        self.release_test_gate = Some(gate);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_release_test_deadline(
        mut self,
        deadline: atm_core::api::RequestDeadline,
    ) -> Self {
        self.release_test_deadline = Some(deadline);
        self
    }

    pub(crate) async fn release_without_input(&mut self) {
        self.resolve(QueueBatchResolution::Released, None).await;
    }

    pub(crate) async fn requeue(&mut self) {
        self.resolve(QueueBatchResolution::Requeued, None).await;
    }

    pub(crate) async fn requeue_after_lease(&mut self) {
        let due = self.batch.as_ref().map(|batch| batch.lease_until);
        self.resolve(QueueBatchResolution::Requeued, due).await;
    }

    pub(crate) fn batch(&self) -> Option<&QueueClaimBatch> {
        self.batch.as_ref()
    }

    pub(crate) async fn settle(&mut self, permit: tokio::sync::OwnedSemaphorePermit) {
        let Some(batch) = self.batch.take() else {
            return;
        };
        self.disarm();
        let store = Arc::clone(&self.store);
        let member = self.member.clone();
        #[cfg(test)]
        let test_gate = self.release_test_gate.clone();
        let (done, finished) = tokio::sync::oneshot::channel();
        let settlement = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            #[cfg(test)]
            if let Some(gate) = test_gate {
                gate.enter_and_wait();
            }
            if let Err(error) = store.resolve_ordinary_batch(
                &member,
                &batch,
                QueueBatchResolution::Settled,
                IsoTimestamp::now(),
            ) {
                tracing::warn!(subsystem = "herdr_queue_wake", action = "queue_claim_settle",
                    error = %atm_error::render(&error), %member, "failed to settle confirmed Herdr prompt");
            }
        });
        // Cancelling the drain's wait leaves the scheduled SQLite write intact.
        self.track_release(tokio::spawn(async move {
            let _ = settlement.await;
            let _ = done.send(());
        }));
        let _ = tokio::time::timeout(super::HERDR_REQUEST_BUDGET, finished).await;
    }

    async fn resolve(&mut self, resolution: QueueBatchResolution, due: Option<IsoTimestamp>) {
        if !self.armed {
            return;
        }
        if resolution == QueueBatchResolution::Requeued {
            self.release_streaks
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&self.member);
        }
        let resolution =
            if resolution == QueueBatchResolution::Released && self.claim_release_action() {
                QueueBatchResolution::Requeued
            } else {
                resolution
            };
        self.armed = false;
        let store = Arc::clone(&self.store);
        let member = self.member.clone();
        let claim = self.claim.clone();
        let batch = self.batch.clone();
        let now = due.unwrap_or_else(IsoTimestamp::now);
        if let Err(error) = self
            .blocking_bridge
            .run(herdr_request_deadline(), move || {
                resolve_claim(
                    store.as_ref(),
                    &member,
                    &claim,
                    batch.as_ref(),
                    resolution,
                    now,
                )
            })
            .await
        {
            let (action, reason) = if resolution == QueueBatchResolution::Requeued {
                ("queue_claim_requeue", "failed to requeue Herdr queue claim")
            } else {
                ("queue_claim_release", "failed to resolve Herdr queue claim")
            };
            tracing::warn!(subsystem = "herdr_queue_wake", action, outcome = "failed", error = %atm_error::render(&error), member = %self.member, "{reason}");
        }
    }

    fn claim_release_action(&self) -> bool {
        let mut streaks = self
            .release_streaks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let streak = streaks.entry(self.member.clone()).or_default();
        if *streak >= HERDR_MAX_CONSECUTIVE_RELEASES {
            streaks.remove(&self.member);
            true
        } else {
            *streak = streak.saturating_add(1);
            false
        }
    }

    fn release_resolution(&self) -> QueueBatchResolution {
        if self.claim_release_action() {
            QueueBatchResolution::Requeued
        } else {
            QueueBatchResolution::Released
        }
    }

    fn release_in_drop(&mut self) {
        if !self.armed {
            return;
        }
        let resolution = self.release_resolution();
        self.armed = false;
        let store = Arc::clone(&self.store);
        let member = self.member.clone();
        let claim = self.claim.clone();
        let batch = self.batch.clone();
        let now = IsoTimestamp::now();
        #[cfg(test)]
        let test_gate = self.release_test_gate.clone();
        #[cfg(test)]
        let signal_gate = test_gate.clone();
        #[cfg(test)]
        let test_deadline = self.release_test_deadline;
        #[cfg(feature = "test-support")]
        let release_test_hook = self.release_test_hook.clone();
        let release = move || {
            #[cfg(feature = "test-support")]
            if let Some(hook) = release_test_hook {
                hook();
            }
            #[cfg(test)]
            if let Some(gate) = test_gate {
                gate.enter_and_wait();
            }
            resolve_claim(
                store.as_ref(),
                &member,
                &claim,
                batch.as_ref(),
                resolution,
                now,
            )
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let bridge = self.blocking_bridge.clone();
            let log_member = self.member.clone();
            let release_handle = handle.spawn(async move {
                #[cfg(test)]
                let deadline = test_deadline.unwrap_or_else(herdr_request_deadline);
                #[cfg(not(test))]
                let deadline = herdr_request_deadline();
                let outcome = bridge.run(deadline, release).await;
                #[cfg(test)]
                if outcome.is_err()
                    && let Some(gate) = signal_gate
                {
                    gate.fail_before_entry();
                }
                if let Err(error) = outcome {
                    tracing::warn!(
                        subsystem = "herdr_queue_wake",
                        action = "queue_claim_release",
                        outcome = "failed",
                        error = %atm_error::render(&error),
                        member = %log_member,
                        "failed to resolve Herdr queue claim during drop"
                    );
                }
            });
            self.track_release(release_handle);
        } else {
            if let Err(error) = release() {
                tracing::warn!(
                    subsystem = "herdr_queue_wake",
                    action = "queue_claim_release",
                    outcome = "failed",
                    error = %atm_error::render(&error),
                    member = %self.member,
                    "failed to resolve Herdr queue claim during drop"
                );
            }
        }
    }

    fn track_release(&self, handle: JoinHandle<()>) {
        let mut handles = self
            .release_handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        handles.retain(|handle| !handle.is_finished());
        handles.push(handle);
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ReleasePendingOnDrop {
    fn drop(&mut self) {
        self.release_in_drop();
        self.service_runtime.set_roster_herdr_wake_pending(
            self.member.team(),
            self.member.agent(),
            false,
        );
    }
}

fn resolve_claim(
    store: &dyn PendingNudgeStore,
    member: &MemberKey,
    claim: &atm_core::boundary::NudgeClaim,
    batch: Option<&QueueClaimBatch>,
    resolution: QueueBatchResolution,
    now: IsoTimestamp,
) -> Result<(), Error> {
    if let Some(batch) = batch {
        return store.resolve_ordinary_batch(member, batch, resolution, now);
    }
    match resolution {
        QueueBatchResolution::Requeued => store.requeue_pending(member, claim),
        QueueBatchResolution::Released => store.release_pending(member, claim),
        QueueBatchResolution::Settled => Ok(()),
    }
}
