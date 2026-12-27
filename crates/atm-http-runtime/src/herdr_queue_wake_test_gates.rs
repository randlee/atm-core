//! Test-only synchronization seams for Herdr queue wake cancellation tests.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::herdr_queue_wake::HerdrQueueWakePump;

pub(crate) type Gate = (Arc<Notify>, Arc<Notify>);

#[derive(Default)]
struct BlockingGateState {
    entered: usize,
    released: bool,
    failed_before_entry: bool,
}

/// A test-owned gate for synchronous work submitted to a blocking thread.
#[derive(Default)]
pub(crate) struct BlockingGate {
    state: Mutex<BlockingGateState>,
    changed: Condvar,
}

impl BlockingGate {
    pub(crate) fn enter_and_wait(&self) {
        let mut state = self.state.lock().expect("blocking gate lock");
        if state.failed_before_entry {
            return;
        }
        state.entered += 1;
        self.changed.notify_all();
        let state = self
            .changed
            .wait_while(state, |state| !state.released)
            .expect("blocking gate state is not poisoned");
        assert!(state.released, "blocking gate was released");
    }

    pub(crate) fn wait_until_entered(&self) -> bool {
        let state = self.state.lock().expect("blocking gate lock");
        let state = self
            .changed
            .wait_while(state, |state| {
                state.entered == 0 && !state.failed_before_entry
            })
            .expect("blocking gate state is not poisoned");
        state.entered > 0
    }

    pub(crate) fn wait_for_entries(&self, target: usize, timeout: std::time::Duration) -> bool {
        let state = self.state.lock().expect("blocking gate lock");
        let (state, wait_result) = self
            .changed
            .wait_timeout_while(state, timeout, |state| {
                state.entered < target && !state.failed_before_entry
            })
            .expect("blocking gate state is not poisoned");
        match (
            state.entered >= target,
            state.failed_before_entry,
            wait_result.timed_out(),
        ) {
            (true, _, _) => true,
            (false, true, _) | (false, false, true) => false,
            (false, false, false) => {
                unreachable!("blocking gate wait ended before entry, failure, or timeout")
            }
        }
    }

    pub(crate) fn entered_count(&self) -> usize {
        self.state.lock().expect("blocking gate lock").entered
    }

    pub(crate) fn signal_entry(&self) {
        let mut state = self.state.lock().expect("blocking gate lock");
        state.entered += 1;
        self.changed.notify_all();
    }

    pub(crate) fn fail_before_entry(&self) {
        let mut state = self.state.lock().expect("blocking gate lock");
        if state.entered == 0 {
            state.failed_before_entry = true;
            self.changed.notify_all();
        }
    }

    pub(crate) fn release(&self) {
        self.state.lock().expect("blocking gate lock").released = true;
        self.changed.notify_all();
    }
}

#[test]
fn blocking_gate_waiter_returns_when_work_fails_before_entry() {
    let gate = BlockingGate::default();

    gate.fail_before_entry();

    assert!(!gate.wait_until_entered());
    gate.enter_and_wait();
}

pub(crate) struct BlockingGateReleaseGuard(pub(crate) Arc<BlockingGate>);

impl Drop for BlockingGateReleaseGuard {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[test]
fn blocking_gate_entry_wait_times_out_when_work_does_not_enter() {
    let gate = BlockingGate::default();

    assert!(!gate.wait_for_entries(1, Duration::ZERO));
}

impl HerdrQueueWakePump {
    pub(crate) fn install_handoff_cleanup_test_gate(&self) -> Gate {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        self.handoff_cleanup_test_gate
            .lock()
            .expect("handoff cleanup gate lock")
            .replace((Arc::clone(&entered), Arc::clone(&release)));
        (entered, release)
    }

    pub(crate) fn install_prompt_started_test_gate(&self) -> Arc<Notify> {
        let entered = Arc::new(Notify::new());
        self.prompt_started_test_gate
            .lock()
            .expect("prompt started gate lock")
            .replace(Arc::clone(&entered));
        entered
    }

    pub(crate) fn notify_prompt_started_test_gate(&self) {
        if let Some(entered) = self
            .prompt_started_test_gate
            .lock()
            .expect("prompt started gate lock")
            .take()
        {
            entered.notify_one();
        }
    }

    pub(crate) fn clear_handoff_cleanup_test_gate(&self) {
        self.handoff_cleanup_test_gate
            .lock()
            .expect("handoff cleanup gate lock")
            .take();
    }

    pub(crate) async fn await_handoff_cleanup_test_gate(&self) {
        let Some((entered, release)) = self
            .handoff_cleanup_test_gate
            .lock()
            .expect("handoff cleanup gate lock")
            .as_ref()
            .cloned()
        else {
            return;
        };
        entered.notify_one();
        release.notified().await;
    }
}
