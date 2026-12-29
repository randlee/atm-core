//! A test-controlled hook deadline source for deterministic runner tests.

/// Advances only when a test explicitly requests expiry, never from elapsed
/// wall-clock time.
#[derive(Debug)]
pub(crate) struct ControlledHookDeadline {
    generation: tokio::sync::watch::Sender<u64>,
    process_registrations: tokio::sync::watch::Sender<u64>,
    #[cfg(test)]
    stdin_pending: tokio::sync::watch::Sender<bool>,
}

impl ControlledHookDeadline {
    pub(crate) fn new() -> Self {
        Self {
            generation: tokio::sync::watch::channel(0).0,
            process_registrations: tokio::sync::watch::channel(0).0,
            #[cfg(test)]
            stdin_pending: tokio::sync::watch::channel(false).0,
        }
    }

    /// Expires all waits already registered against this test-owned source.
    #[cfg(test)]
    pub(crate) fn advance(&self) {
        self.generation
            .send_modify(|value| *value = value.wrapping_add(1));
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_process_registration(&self) {
        let mut registrations = self.process_registrations.subscribe();
        registrations
            .wait_for(|value| *value > 0)
            .await
            .expect("controlled hook deadline sender alive");
    }

    #[cfg(test)]
    pub(super) fn stdin_observer(&self) -> tokio::sync::watch::Sender<bool> {
        self.stdin_pending.clone()
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_stdin_pending(&self) {
        self.stdin_pending
            .subscribe()
            .wait_for(|pending| *pending)
            .await
            .expect("stdin observer alive");
    }

    pub(super) async fn wait_for_advance(&self) {
        let mut generation = self.generation.subscribe();
        let current = *generation.borrow_and_update();
        generation
            .wait_for(|value| *value != current)
            .await
            .expect("controlled hook deadline sender alive");
    }

    pub(super) async fn wait_for_process_advance(&self) {
        let mut generation = self.generation.subscribe();
        let current = *generation.borrow_and_update();
        self.process_registrations
            .send_modify(|value| *value = value.wrapping_add(1));
        generation
            .wait_for(|value| *value != current)
            .await
            .expect("controlled hook deadline sender alive");
    }
}

#[cfg(test)]
mod tests {
    use super::ControlledHookDeadline;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    #[tokio::test]
    async fn registration_and_expiry_are_not_lost_when_observed_late() {
        let deadline = ControlledHookDeadline::new();
        let mut process = pin!(deadline.wait_for_process_advance());
        let mut context = Context::from_waker(Waker::noop());
        assert!(process.as_mut().poll(&mut context).is_pending());
        deadline.wait_for_process_registration().await;
        deadline.advance();
        assert!(matches!(
            process.as_mut().poll(&mut context),
            Poll::Ready(())
        ));
    }
}
