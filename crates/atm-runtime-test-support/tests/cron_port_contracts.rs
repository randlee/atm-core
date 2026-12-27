//! External consumers for the frozen BK-9 cron and sender ports.
//!
//! The calls here intentionally use the published test doubles through their
//! traits.  They are deterministic contract checks rather than implementation
//! tests for the doubles themselves.

use atm_core::boundary::CronLifecycleNudger;
use atm_runtime_test_support::RecordingCronLifecycleNudger;
use atm_storage::testing::{InMemoryCommittedCronNoticeRecord, InMemoryCronTransitionStore};
use atm_storage::{
    AgentName, CronCommitResult, CronDeliveryKey, CronDiagnosticDetail, CronGeneration,
    CronLifecycleEvent, CronName, CronNoticeIntent, CronNoticeKey, CronRunTransition,
    CronScheduleId, CronSuccess, CronTransitionStore, CronTransitionWrite, DeliveryReceipt,
    IsoTimestamp, TeamName,
};

fn fixed_time() -> IsoTimestamp {
    "2026-01-02T03:04:05Z".parse().expect("fixed timestamp")
}

fn notice() -> CronNoticeIntent {
    let record = InMemoryCommittedCronNoticeRecord::new(
        CronNoticeKey {
            schedule_id: CronScheduleId::new(7),
            generation: CronGeneration::FIRST,
            transition_seq: 3,
        },
        TeamName::from_validated("team"),
        AgentName::from_validated("creator"),
        CronName::parse("nightly").expect("fixed name"),
        CronLifecycleEvent::Stopped {
            message: CronDiagnosticDetail::parse("completed".into()).expect("fixed detail"),
        },
    );
    CronNoticeIntent::from_committed(&record)
}

#[tokio::test]
async fn lifecycle_consumer_delivers_the_persisted_notice_unchanged() {
    let nudger = RecordingCronLifecycleNudger::default();
    nudger
        .replies
        .lock()
        .expect("reply queue")
        .push_back(Ok(DeliveryReceipt::Accepted {
            receipt_id: "receipt-7".into(),
        }));
    let persisted = notice();

    let receipt = nudger.deliver(&persisted).await.expect("delivery");

    assert_eq!(
        receipt,
        DeliveryReceipt::Accepted {
            receipt_id: "receipt-7".into()
        }
    );
    assert_eq!(
        nudger
            .delivered
            .lock()
            .expect("recorded delivery")
            .as_slice(),
        &[persisted]
    );
}

#[test]
fn transition_store_consumer_commits_and_marks_the_same_lifecycle_key() {
    let store = InMemoryCronTransitionStore::default();
    let persisted = notice();
    let key = CronDeliveryKey::Lifecycle(persisted.key());
    store
        .commit_results
        .lock()
        .expect("commit queue")
        .push_back(Ok(CronCommitResult::Applied {
            intents: vec![atm_storage::CronDeliveryIntent::Lifecycle(
                persisted.clone(),
            )],
        }));

    let result = store
        .commit(CronTransitionWrite {
            id: persisted.key().schedule_id,
            generation: persisted.key().generation,
            at: fixed_time(),
            transition: CronRunTransition::Success {
                outcome: CronSuccess::Ok,
            },
            outputs: vec![],
        })
        .expect("commit result");
    assert_eq!(
        result,
        CronCommitResult::Applied {
            intents: vec![atm_storage::CronDeliveryIntent::Lifecycle(persisted)]
        }
    );
    assert!(
        store
            .mark_delivered(key, DeliveryReceipt::Suppressed)
            .expect("mark delivery")
    );
    assert_eq!(store.writes.lock().expect("writes").len(), 1);
    assert_eq!(store.delivered.lock().expect("deliveries").len(), 1);
}
