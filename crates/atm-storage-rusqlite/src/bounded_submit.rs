//! Deadline-bounded submission from blocking callers to Tokio worker queues.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Instant;

use tokio::sync::mpsc::{Sender, error::TrySendError};

/// One per queue. The receiver signals it after each successful dequeue.
pub(crate) struct DequeueSignal {
    generation: Mutex<u64>,
    changed: Condvar,
}

impl DequeueSignal {
    pub(crate) fn new() -> Self {
        Self {
            generation: Mutex::new(0),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn notify(&self) {
        let mut generation = self
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *generation = generation.wrapping_add(1);
        self.changed.notify_all();
    }

    pub(crate) fn generation(&self) -> u64 {
        *self
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn wait_for_change(&self, observed: u64, deadline: Instant) -> bool {
        let generation = self
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (guard, timeout) = self
            .changed
            .wait_timeout_while(
                generation,
                deadline.saturating_duration_since(Instant::now()),
                |current| *current == observed,
            )
            .unwrap_or_else(PoisonError::into_inner);
        drop(guard);
        timeout.timed_out()
    }
}

#[derive(Debug)]
pub(crate) enum SubmitError<T> {
    Saturated(T),
    DeadlineExpired(T),
    Closed(T),
}

pub(crate) enum Retry<E> {
    Full(E),
    Closed(E),
}

pub(crate) fn wait_bounded<R, E>(
    signal: &DequeueSignal,
    deadline: Instant,
    try_operation: impl FnMut() -> Result<R, Retry<E>>,
) -> Result<R, SubmitError<E>> {
    wait_bounded_with(
        signal,
        deadline,
        try_operation,
        Instant::now,
        DequeueSignal::wait_for_change,
    )
}

fn wait_bounded_with<R, E>(
    signal: &DequeueSignal,
    deadline: Instant,
    mut try_operation: impl FnMut() -> Result<R, Retry<E>>,
    now: impl Fn() -> Instant,
    mut wait: impl FnMut(&DequeueSignal, u64, Instant) -> bool,
) -> Result<R, SubmitError<E>> {
    let mut waited = false;
    loop {
        // Capture before trying so a concurrent release cannot be missed.
        let generation = signal.generation();
        let value = match try_operation() {
            Ok(value) => return Ok(value),
            Err(Retry::Closed(error)) => return Err(SubmitError::Closed(error)),
            Err(Retry::Full(value)) => value,
        };
        if now() >= deadline {
            return Err(if waited {
                SubmitError::DeadlineExpired(value)
            } else {
                SubmitError::Saturated(value)
            });
        }
        if wait(signal, generation, deadline) || now() >= deadline {
            return Err(SubmitError::DeadlineExpired(value));
        }
        waited = true;
    }
}

pub(crate) fn submit_bounded<T>(
    sender: &Sender<T>,
    signal: &DequeueSignal,
    item: T,
    deadline: Instant,
) -> Result<(), SubmitError<T>> {
    submit_bounded_with(
        sender,
        signal,
        item,
        deadline,
        Instant::now,
        DequeueSignal::wait_for_change,
    )
}

fn submit_bounded_with<T>(
    sender: &Sender<T>,
    signal: &DequeueSignal,
    item: T,
    deadline: Instant,
    now: impl Fn() -> Instant,
    wait: impl FnMut(&DequeueSignal, u64, Instant) -> bool,
) -> Result<(), SubmitError<T>> {
    match wait_bounded_with(
        signal,
        deadline,
        || {
            sender.try_reserve().map_err(|error| match error {
                TrySendError::Full(()) => Retry::Full(()),
                TrySendError::Closed(()) => Retry::Closed(()),
            })
        },
        now,
        wait,
    ) {
        Ok(permit) => {
            permit.send(item);
            Ok(())
        }
        Err(SubmitError::Saturated(())) => Err(SubmitError::Saturated(item)),
        Err(SubmitError::DeadlineExpired(())) => Err(SubmitError::DeadlineExpired(item)),
        Err(SubmitError::Closed(())) => Err(SubmitError::Closed(item)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atm_storage::testing::HANG_GUARD;
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};
    use tokio::time::timeout;

    #[test]
    fn full_queue_with_no_wait_budget_returns_the_item_as_saturated() {
        let (sender, _receiver) = mpsc::channel(1);
        sender.try_send(1).expect("fill queue");
        let deadline = Instant::now();
        let error = submit_bounded_with(
            &sender,
            &DequeueSignal::new(),
            2,
            deadline,
            || deadline,
            |_, _, _| panic!("expired submission must not wait"),
        );
        assert!(matches!(error, Err(SubmitError::Saturated(2))));
    }

    #[test]
    fn full_queue_with_no_dequeue_expires_after_waiting() {
        let (sender, _receiver) = mpsc::channel(1);
        sender.try_send(1).expect("fill queue");
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let now = Cell::new(start);
        let error = submit_bounded_with(
            &sender,
            &DequeueSignal::new(),
            2,
            deadline,
            || now.get(),
            |_, _, limit| {
                now.set(limit);
                false
            },
        );
        assert!(matches!(error, Err(SubmitError::DeadlineExpired(2))));
    }

    #[tokio::test]
    async fn dequeue_releases_a_blocked_submission() {
        let (sender, mut receiver) = mpsc::channel(1);
        sender.try_send(1).expect("fill queue");
        let signal = Arc::new(DequeueSignal::new());
        let submit_signal = Arc::clone(&signal);
        let (waiting, observed_wait) = oneshot::channel();
        let submit = tokio::task::spawn_blocking(move || {
            let mut waiting = Some(waiting);
            submit_bounded_with(
                &sender,
                &submit_signal,
                2,
                Instant::now() + HANG_GUARD,
                Instant::now,
                |signal, generation, deadline| {
                    if let Some(waiting) = waiting.take() {
                        let _ = waiting.send(());
                    }
                    signal.wait_for_change(generation, deadline)
                },
            )
        });
        timeout(HANG_GUARD, observed_wait)
            .await
            .expect("submission reaches the wait")
            .expect("wait notification");
        assert_eq!(receiver.try_recv().expect("dequeue first item"), 1);
        signal.notify();
        timeout(HANG_GUARD, submit)
            .await
            .expect("submission returns")
            .expect("join submitter")
            .expect("queue accepts second item");
        assert_eq!(receiver.try_recv().expect("dequeue second item"), 2);
    }

    #[test]
    fn released_tool_permit_uses_the_shared_wait_protocol() {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
        let mut held = Some(
            Arc::clone(&semaphore)
                .try_acquire_owned()
                .expect("initial permit"),
        );
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let result = wait_bounded_with(
            &DequeueSignal::new(),
            deadline,
            || {
                Arc::clone(&semaphore)
                    .try_acquire_owned()
                    .map_err(|error| match error {
                        tokio::sync::TryAcquireError::NoPermits => Retry::Full(()),
                        tokio::sync::TryAcquireError::Closed => Retry::Closed(()),
                    })
            },
            || start,
            |_, _, _| {
                drop(held.take());
                false
            },
        );
        assert!(result.is_ok(), "released permit must be acquired");
    }

    #[test]
    fn timed_out_wait_returns_deadline_without_retrying() {
        let start = Instant::now();
        let tries = Cell::new(0);
        let result: Result<(), SubmitError<()>> = wait_bounded_with(
            &DequeueSignal::new(),
            start + Duration::from_secs(1),
            || {
                tries.set(tries.get() + 1);
                Err(Retry::Full(()))
            },
            || start,
            |_, _, _| true,
        );
        assert!(matches!(result, Err(SubmitError::DeadlineExpired(()))));
        assert_eq!(tries.get(), 1);
    }

    #[test]
    fn closed_queue_returns_the_item() {
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        assert!(matches!(
            submit_bounded(&sender, &DequeueSignal::new(), 1, Instant::now()),
            Err(SubmitError::Closed(1))
        ));
    }
}
