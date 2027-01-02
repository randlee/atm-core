#![cfg(test)]

use super::*;

#[tokio::test]
async fn offline_backlog_coalesces_and_restart_does_not_replay() {
    let (root, runtime, fake, offline_pump, health, key) = build_test_pump_with_agents(Vec::new());
    let mut ids = Vec::new();
    for _ in 0..235 {
        ids.push(queue_message(
            root.path(),
            &runtime,
            key.team(),
            key.agent().as_str(),
        ));
    }
    offline_pump.tick_once().await;
    assert!(
        prompt_texts(&fake).is_empty(),
        "an absent member receives no prompt"
    );
    let now = Arc::new(Mutex::new(
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap(),
    ));
    let pump = pump_with_clock(
        runtime.clone(),
        fake.clone(),
        health.clone(),
        Arc::clone(&now),
    );
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    let prompts = prompt_texts(&fake);
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("236 unread messages"));
    assert!(!prompts[0].contains("0 tasks"));
    assert!(prompts[0].contains("atm read --unread"));
    for id in &ids {
        assert!(
            pending_state(root.path(), &key, *id).0.is_none(),
            "snapshot marker settled"
        );
    }
    let mailbox = runtime
        .list_messages_async(atm_storage::MessageQuery {
            team: key.team().clone(),
            agent: key.agent().clone(),
            sender: None,
            task_id: None,
            limit: None,
        })
        .await
        .unwrap();
    assert_eq!(mailbox.len(), 236, "all queued messages remain accessible");
    assert!(
        mailbox.iter().all(|message| !message.envelope.read),
        "a prompt never reads mail"
    );
    for id in &ids {
        assert!(
            mailbox
                .iter()
                .any(|message| message.message_key == atm_storage::MessageKey::from(*id))
        );
    }
    let restarted = pump_with_clock(runtime, fake.clone(), health, now);
    queue_idle_result(&fake, &key);
    restarted.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        1,
        "restart cannot replay the settled backlog"
    );
}

struct SaturatingSelector {
    bridge: BoundedBlockingBridge,
    reservation: Mutex<Option<tokio::sync::OwnedSemaphorePermit>>,
    emitter: FakeEmitter,
}

impl atm_core::boundary::sealed::Sealed for SaturatingSelector {}
impl MessageReceivedHookSelector for SaturatingSelector {
    fn select_emitter(
        &self,
        _: &BuiltInPostSendDispatch,
    ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
        *self.reservation.lock().unwrap() = Some(
            self.bridge
                .try_reserve()
                .expect("storage permit before handoff"),
        );
        Some(&self.emitter)
    }
}

#[tokio::test]
async fn settlement_admission_failure_defers_prompt_until_restart() {
    let (root, runtime, fake, old, health, key) = build_test_pump();
    drop(old);
    let message = queue_message(root.path(), &runtime, key.team(), key.agent().as_str());
    let now = Arc::new(Mutex::new("2030-01-01T00:00:00Z".parse().unwrap()));
    let bridge = BoundedBlockingBridge::new(std::num::NonZeroUsize::MIN, health.clone());
    let selector = Arc::new(SaturatingSelector {
        bridge: bridge.clone(),
        reservation: Mutex::new(None),
        emitter: FakeEmitter {
            process: fake.clone(),
        },
    });
    let mut pump = pump_with_selector(runtime, fake.clone(), health.clone(), now.clone(), selector);
    pump.blocking_bridge = bridge;
    pump.tick_once().await;

    assert!(prompt_texts(&fake).is_empty());
    let (due, attempt) = pending_state(root.path(), &key, message);
    assert_eq!(attempt, 0);
    assert_eq!(due.as_deref(), Some("2030-01-01T00:01:00+00:00"));
    drop(pump);

    *now.lock().unwrap() = "2030-01-01T00:01:00Z".parse().unwrap();
    for _ in 0..2 {
        let reopened = open_isolated_sqlite_boundary(root.path())
            .unwrap()
            .service_runtime;
        let restarted = pump_with_clock(reopened, fake.clone(), health.clone(), now.clone());
        queue_idle_result(&fake, &key);
        restarted.tick_once().await;
        assert_eq!(prompt_texts(&fake).len(), 1);
        assert_eq!(pending_state(root.path(), &key, message), (None, 0));
    }
}

#[tokio::test]
async fn cancelling_the_confirmed_settlement_wait_does_not_replay_after_restart() {
    use crate::herdr_queue_wake::{CandidateTarget, HerdrCandidate, HerdrQueueWakeStats};
    use crate::herdr_queue_wake_test_gates::{BlockingGate, BlockingGateReleaseGuard};

    let (root, runtime, fake, pump, health, key) = build_test_pump();
    let message = queue_message(root.path(), &runtime, key.team(), key.agent().as_str());
    let store = runtime.pending_nudge_store().unwrap();
    let now = "2030-01-01T00:00:00Z".parse().unwrap();
    let expiry = atm_core::boundary::next_reminder_due(now);
    let batch = store
        .lease_ordinary_batch(&key, now, expiry)
        .unwrap()
        .unwrap();
    let claim = batch.claims[0].clone();
    let gate = Arc::new(BlockingGate::default());
    let _unblock_on_panic = BlockingGateReleaseGuard(gate.clone());
    let mut release = pump
        .release_guard(&store, &key, &claim, Some(batch))
        .with_release_test_gate(gate.clone());
    let member = HerdrCandidate {
        key: key.clone(),
        pending: true,
        target: CandidateTarget::RosterOnly,
    };
    let dispatch = pump
        .rebuild_dispatch(&member, claim.msg)
        .await
        .unwrap()
        .unwrap();
    let mut stats = HerdrQueueWakeStats::default();
    {
        let mut settled = std::pin::pin!(pump.emit_claim(
            dispatch,
            &member,
            claim,
            &mut release,
            &mut stats,
            Some(0),
        ));
        std::future::poll_fn(|cx| {
            assert!(
                settled.as_mut().poll(cx).is_pending(),
                "SQLite write is gated"
            );
            std::task::Poll::Ready(())
        })
        .await;
        assert_eq!(
            prompt_texts(&fake).len(),
            1,
            "Herdr accepted before cancellation"
        );
        assert_eq!(
            pump.blocking_bridge.available_permits(),
            HERDR_MAX_PROMPTS_PER_TICK - 1
        );
    }
    drop(release);
    assert_eq!(
        pending_state(root.path(), &key, message).0,
        Some(expiry.to_string())
    );
    gate.release();
    pump.await_release_handles(RequestDeadline::after(atm_core::test_support::HANG_GUARD))
        .await;
    assert_eq!(pending_state(root.path(), &key, message), (None, 0));
    drop((pump, store, runtime));

    let reopened = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .service_runtime;
    let restarted = pump_with_clock(reopened, fake.clone(), health, Arc::new(Mutex::new(expiry)));
    queue_idle_result(&fake, &key);
    restarted.tick_once().await;
    assert_eq!(prompt_texts(&fake).len(), 1);
}

#[tokio::test]
async fn new_mail_waits_for_an_observed_working_idle_cycle() {
    let (root, runtime, fake, _old, health, key) = build_test_pump();
    let now = Arc::new(Mutex::new(
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap(),
    ));
    let pump = pump_with_clock(runtime.clone(), fake.clone(), health, Arc::clone(&now));
    let deferred = queue_message(root.path(), &runtime, key.team(), key.agent().as_str());
    runtime
        .pending_nudge_store()
        .unwrap()
        .rearm_pending_after_handoff(
            &key,
            &deferred,
            IsoTimestamp::from_str("2030-01-01T00:01:00Z").unwrap(),
        )
        .unwrap();
    pump.tick_once().await;
    assert_eq!(prompt_texts(&fake).len(), 1);
    assert!(
        pending_state(root.path(), &key, deferred).0.is_some(),
        "future marker was not in the first snapshot"
    );
    let later = queue_message(root.path(), &runtime, key.team(), key.agent().as_str());
    *now.lock().unwrap() = IsoTimestamp::from_str("2030-01-01T00:01:00Z").unwrap();
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        1,
        "new mail does not prompt during the same idle episode"
    );
    assert!(pending_state(root.path(), &key, later).0.is_some());
    assert!(
        pending_state(root.path(), &key, deferred).0.is_some(),
        "a newly due marker stays pending during the episode"
    );
    *now.lock().unwrap() = IsoTimestamp::from_str("2030-01-01T00:02:00Z").unwrap();
    queue_status_result(&fake, std::slice::from_ref(&key), HerdrAgentStatus::Working);
    pump.tick_once().await;
    *now.lock().unwrap() = IsoTimestamp::from_str("2030-01-01T00:03:00Z").unwrap();
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(prompt_texts(&fake).len(), 2);
    assert!(pending_state(root.path(), &key, later).0.is_none());
    assert!(
        pending_state(root.path(), &key, deferred).0.is_none(),
        "next episode settles the deferred marker"
    );
}

struct UncertainThenAccepted(AtomicUsize);
impl atm_core::boundary::sealed::Sealed for UncertainThenAccepted {}
impl MessageReceivedHookSelector for UncertainThenAccepted {
    fn select_emitter(
        &self,
        _: &BuiltInPostSendDispatch,
    ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
        Some(self)
    }
}
impl AsyncMessageReceivedHookEmitter for UncertainThenAccepted {
    fn emit_received_message(
        &self,
        _: BuiltInPostSendDispatch,
        _: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, Error>> + Send + '_>> {
        let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
        Box::pin(async move {
            if first {
                Err(atm_error::from_code_with_defaults(
                    atm_error::ATM_DAEMON_MAY_HAVE_EXECUTED,
                    "uncertain",
                ))
            } else {
                Ok(PostSendEmissionPath::LocalHerdr)
            }
        })
    }
}

#[tokio::test]
async fn uncertain_handoff_retries_once_after_injected_lease_expiry() {
    let (root, runtime, fake, _old, health, key) = build_test_pump();
    let message = queue_message(root.path(), &runtime, key.team(), key.agent().as_str());
    let clock = Arc::new(Mutex::new(
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap(),
    ));
    let emitter = Arc::new(UncertainThenAccepted(AtomicUsize::new(0)));
    let pump = pump_with_selector(
        runtime,
        fake.clone(),
        health,
        Arc::clone(&clock),
        emitter.clone(),
    );
    pump.tick_once().await;
    assert_eq!(emitter.0.load(Ordering::SeqCst), 1);
    let (due, attempt) = pending_state(root.path(), &key, message);
    assert_eq!(attempt, 1, "uncertain handoff consumes an attempt");
    assert_eq!(due.as_deref(), Some("2030-01-01T00:01:00+00:00"));
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        emitter.0.load(Ordering::SeqCst),
        1,
        "lease blocks an immediate retry"
    );
    *clock.lock().unwrap() = IsoTimestamp::from_str("2030-01-01T00:01:00Z").unwrap();
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(emitter.0.load(Ordering::SeqCst), 2);
    assert!(pending_state(root.path(), &key, message).0.is_none());
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        emitter.0.load(Ordering::SeqCst),
        2,
        "successful retry settles the batch"
    );
}

#[tokio::test]
async fn activity_observed_during_handoff_is_not_lost() {
    let (root, runtime, fake, _old, health, key) = build_test_pump();
    let clock = Arc::new(Mutex::new(
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap(),
    ));
    let pump = Arc::new(pump_with_clock(
        runtime.clone(),
        fake.clone(),
        health,
        Arc::clone(&clock),
    ));
    let gate = fake.block_next_prompt();
    let started = pump.install_prompt_started_test_gate();
    let running = tokio::spawn({
        let pump = Arc::clone(&pump);
        async move { pump.tick_once().await }
    });
    tokio::time::timeout(atm_core::test_support::HANG_GUARD, started.notified())
        .await
        .expect("pump reaches the controlled prompt handoff");
    let later = queue_message(root.path(), &runtime, key.team(), key.agent().as_str());
    *clock.lock().unwrap() = IsoTimestamp::from_str("2030-01-01T00:00:01Z").unwrap();
    queue_status_result(&fake, std::slice::from_ref(&key), HerdrAgentStatus::Working);
    pump.tick_once().await;
    *clock.lock().unwrap() = IsoTimestamp::from_str("2030-01-01T00:00:02Z").unwrap();
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert!(
        pending_state(root.path(), &key, later).0.is_some(),
        "no concurrent handoff for one member"
    );
    gate.notify_one();
    tokio::time::timeout(atm_core::test_support::HANG_GUARD, running)
        .await
        .expect("pump completes after the prompt gate opens")
        .expect("pump task joins");
    *clock.lock().unwrap() = IsoTimestamp::from_str("2030-01-01T00:00:03Z").unwrap();
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        2,
        "working followed by idle starts a new episode"
    );
    assert!(pending_state(root.path(), &key, later).0.is_none());
}

#[tokio::test]
async fn gated_new_mail_does_not_suppress_due_task_reminder() {
    let (root, runtime, fake, _old, health, key) = build_test_pump();
    let task: TaskId = "COALESCED-TASK".parse().unwrap();
    queue_task_message(
        root.path(),
        &runtime,
        key.team(),
        key.agent().as_str(),
        task.clone(),
    );
    let clock = Arc::new(Mutex::new(
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap(),
    ));
    let pump = pump_with_clock(runtime.clone(), fake.clone(), health, Arc::clone(&clock));
    pump.tick_once().await;
    assert_eq!(pump.stats().prompted, 1);
    assert_eq!(
        pump.stats().task_reminders,
        0,
        "task reminder does not share the inbox tick"
    );
    let later = queue_message(root.path(), &runtime, key.team(), key.agent().as_str());
    *clock.lock().unwrap() = IsoTimestamp::from_str("2030-01-01T00:01:00Z").unwrap();
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        pump.stats().task_reminders,
        1,
        "gated mail cannot block task reminders"
    );
    assert!(prompt_texts(&fake).last().unwrap().contains(task.as_str()));
    assert!(pending_state(root.path(), &key, later).0.is_some());
}

#[tokio::test]
async fn read_but_unacknowledged_mail_is_actionable_without_acknowledging_it() {
    let (root, runtime, fake, _old, health, key) = build_test_pump();
    clear_pending_markers(root.path(), &runtime, &key);
    let message =
        queue_requires_ack_message(root.path(), &runtime, key.team(), key.agent().as_str());
    close_message(root.path(), &runtime, &key, message);
    assert!(acknowledgement_is_pending(root.path(), &key, message));
    assert!(pending_state(root.path(), &key, message).0.is_some());
    let clock = Arc::new(Mutex::new(
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap(),
    ));
    let pump = pump_with_clock(runtime, fake.clone(), health, clock);
    pump.tick_once().await;
    let prompts = prompt_texts(&fake);
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("0 unread messages"));
    assert!(prompts[0].contains("1 pending acknowledgements"));
    assert!(prompts[0].contains("atm read --pending-ack"));
    assert!(!prompts[0].contains("atm read --unread"));
    assert!(
        acknowledgement_is_pending(root.path(), &key, message),
        "notification must not acknowledge mail"
    );
}
