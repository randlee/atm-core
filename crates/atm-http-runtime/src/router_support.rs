//! Shared router-local async support primitives.

use sc_error::Error;
use std::future::Future;

use std::num::NonZeroUsize;

use std::sync::Arc;

use atm_core::LocalServiceRuntime;
use atm_core::api::{AuthenticatedIngress, RequestDeadline};
use atm_core::send::{
    SendMessageSource, WriteRequest, WriteSourcePreflight, preflight_write_source_request,
};

use atm_core::request_budget::RESPONSE_HANDOFF_GRACE;

use atm_core::protocol::{RequestId, ResponseEnvelope, SendResponseEnvelope};

use atm_core::send::{WarningEntry, WriteOutcome};
use atm_core::types::{AgentName, TeamName};

use crate::RuntimeHealth;

pub(crate) fn retry_deferred_marker<F>(health: &RuntimeHealth, mut mark: F) -> Result<(), Error>
where
    F: FnMut() -> Result<(), Error>,
{
    match mark() {
        Ok(()) => Ok(()),
        Err(error) => {
            health.record_queue_marker_set_failure();
            tracing::warn!(
                subsystem = "atm_core.queue",
                action = "queue_marker_set",
                outcome = "failed",
                error = %atm_error::render(&error),
                "retrying deferred write queue marker"
            );
            match mark() {
                Ok(()) => Ok(()),
                Err(retry_error) => {
                    health.record_queue_marker_set_failure();
                    Err(retry_error)
                }
            }
        }
    }
}

/// Bounded bridge for synchronous core operations that are not storage-writer
/// submissions.
///
/// Durable message admission uses the async storage boundary directly. The
/// deferred queue marker is the one post-admission exception: its capability
/// is intentionally synchronous, so the marker transaction enters this bridge
/// before the request leaves the router.
#[derive(Clone)]
pub(crate) struct ControlPathSyncBridge {
    bridge: BoundedBlockingBridge,
}

/// The completion behavior for a blocking operation admitted by
/// [`BoundedBlockingBridge`].
#[derive(Clone, Copy)]
enum BlockingCompletionPolicy {
    /// Durable control-path work must finish once it has started.
    AwaitCompletion,
    /// Source preflight may return at the request deadline; its blocking job
    /// keeps its permit until it exits so permanent stalls cannot accumulate.
    AbandonResponseAtDeadline,
}

#[derive(Clone, Copy)]
enum BlockingStallCounter {
    CoreBridge,
    WriteSourcePreflight,
}

#[derive(Clone)]
pub struct BoundedBlockingBridge {
    permits: Arc<tokio::sync::Semaphore>,
    runtime_health: RuntimeHealth,
    #[cfg(test)]
    clock: Option<(
        Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
        std::time::Instant,
    )>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptHandoffFailureReason {
    Storage,
    Timeout,
    Saturated,
}

impl PromptHandoffFailureReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Storage => "storage",
            Self::Timeout => "timeout",
            Self::Saturated => "saturated",
        }
    }
}

enum BlockingBridgeError {
    DeadlineBeforeStart,
    DeadlineAfterStart,
    Closed,
    Join(tokio::task::JoinError),
    Operation(Error),
}

impl BoundedBlockingBridge {
    #[must_use]
    pub fn new(capacity: NonZeroUsize, runtime_health: RuntimeHealth) -> Self {
        Self {
            permits: Arc::new(tokio::sync::Semaphore::new(capacity.get())),
            runtime_health,
            #[cfg(test)]
            clock: None,
        }
    }

    #[cfg(test)]
    fn now(&self) -> std::time::Instant {
        if let Some((clock, _)) = &self.clock {
            return clock();
        }
        std::time::Instant::now()
    }

    #[cfg(test)]
    pub(crate) fn set_test_clock(
        &mut self,
        clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
        deadline_at: std::time::Instant,
    ) {
        self.clock = Some((clock, deadline_at));
    }

    #[cfg(test)]
    fn remaining(&self, deadline: RequestDeadline) -> Option<std::time::Duration> {
        match &self.clock {
            Some((clock, deadline_at)) => {
                assert_eq!(
                    deadline,
                    RequestDeadline::after_at(*deadline_at, std::time::Duration::ZERO)
                );
                deadline_at
                    .checked_duration_since(clock())
                    .filter(|duration| !duration.is_zero())
            }
            None => deadline.remaining(),
        }
    }

    #[cfg(test)]
    pub(crate) fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }

    pub(crate) fn try_reserve(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.permits).try_acquire_owned().ok()
    }

    /// Runs synchronous work without allowing either permit admission or the
    /// caller's response wait to outlive the supplied absolute deadline.
    ///
    /// A job which has already started remains alive with its permit held
    /// until it exits. This bounds stalled work without pretending Tokio can
    /// cancel a running blocking closure.
    pub async fn run<T, F>(&self, deadline: RequestDeadline, job: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, Error> + Send + 'static,
    {
        self.run_with_policy(
            deadline,
            BlockingCompletionPolicy::AbandonResponseAtDeadline,
            BlockingStallCounter::CoreBridge,
            job,
        )
        .await
        .map_err(blocking_bridge_error)
    }

    async fn run_with_policy<T, F>(
        &self,
        deadline: RequestDeadline,
        policy: BlockingCompletionPolicy,
        stall_counter: BlockingStallCounter,
        job: F,
    ) -> Result<T, BlockingBridgeError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, Error> + Send + 'static,
    {
        #[cfg(test)]
        let remaining = self
            .remaining(deadline)
            .ok_or(BlockingBridgeError::DeadlineBeforeStart)?;
        #[cfg(not(test))]
        let remaining = deadline
            .remaining()
            .ok_or(BlockingBridgeError::DeadlineBeforeStart)?;
        let permit = tokio::time::timeout(remaining, Arc::clone(&self.permits).acquire_owned())
            .await
            .map_err(|_| BlockingBridgeError::DeadlineBeforeStart)?
            .map_err(|_| BlockingBridgeError::Closed)?;
        #[cfg(test)]
        if self.remaining(deadline).is_none() {
            return Err(BlockingBridgeError::DeadlineBeforeStart);
        }
        #[cfg(not(test))]
        if deadline.expired() {
            return Err(BlockingBridgeError::DeadlineBeforeStart);
        }
        #[cfg(test)]
        let started_at = self.now();
        #[cfg(not(test))]
        let started_at = std::time::Instant::now();
        match policy {
            BlockingCompletionPolicy::AwaitCompletion => {
                let outcome = tokio::task::spawn_blocking(job)
                    .await
                    .map_err(BlockingBridgeError::Join)?;
                #[cfg(test)]
                let elapsed = self.now().saturating_duration_since(started_at);
                #[cfg(test)]
                if elapsed > remaining {
                    self.record_stall(stall_counter, elapsed, remaining);
                }
                #[cfg(not(test))]
                if started_at.elapsed() > remaining {
                    self.record_stall(stall_counter, started_at.elapsed(), remaining);
                }
                drop(permit);
                outcome.map_err(BlockingBridgeError::Operation)
            }
            BlockingCompletionPolicy::AbandonResponseAtDeadline => {
                let outcome = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    job()
                });
                match tokio::time::timeout(remaining, outcome).await {
                    Ok(Ok(result)) => result.map_err(BlockingBridgeError::Operation),
                    Ok(Err(source)) => Err(BlockingBridgeError::Join(source)),
                    Err(_) => {
                        #[cfg(test)]
                        let elapsed = self.now().saturating_duration_since(started_at);
                        #[cfg(test)]
                        self.record_stall(stall_counter, elapsed, remaining);
                        #[cfg(not(test))]
                        self.record_stall(stall_counter, started_at.elapsed(), remaining);
                        Err(BlockingBridgeError::DeadlineAfterStart)
                    }
                }
            }
        }
    }

    fn record_stall(
        &self,
        counter: BlockingStallCounter,
        elapsed: std::time::Duration,
        budget: std::time::Duration,
    ) {
        let subsystem = match counter {
            BlockingStallCounter::CoreBridge => {
                self.runtime_health.record_blocking_core_bridge_stall();
                "atm_http_runtime.blocking_core_bridge"
            }
            BlockingStallCounter::WriteSourcePreflight => {
                self.runtime_health.record_write_source_preflight_stall();
                "atm_http_runtime.write_source_preflight"
            }
        };
        tracing::warn!(
            subsystem,
            action = "blocking_job",
            outcome = "budget_exceeded",
            ?elapsed,
            ?budget,
            "bounded blocking job outlived its remaining request budget"
        );
    }
}

fn blocking_bridge_error(error: BlockingBridgeError) -> Error {
    match error {
        BlockingBridgeError::DeadlineBeforeStart => atm_error::from_code_with_defaults(
            atm_error::ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START,
            "blocking work did not start before its request deadline",
        ),
        BlockingBridgeError::DeadlineAfterStart => atm_error::from_code_with_defaults(
            atm_error::ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START,
            "blocking work timed out before its request deadline",
        ),
        BlockingBridgeError::Closed => {
            atm_error::atm_daemon_unavailable_default("bounded blocking bridge is shutting down")
        }
        BlockingBridgeError::Join(source) => atm_error::from_code_with_defaults(
            atm_error::ATM_INTERNAL_ERROR,
            "blocking task ended unexpectedly",
        )
        .with_source(source),
        BlockingBridgeError::Operation(error) => error,
    }
}

/// Bounded blocking admission for caller-owned write source preflight.
///
/// Template verification and file-policy evaluation can re-open caller-owned
/// paths and block on host filesystem policy. They are isolated from Tokio
/// workers and capped independently of reads. A timed-out task retains its
/// permit until it exits, preventing an unbounded blocked-task buildup.
#[derive(Clone)]
pub(crate) struct WriteSourcePreflightBridge {
    bridge: BoundedBlockingBridge,
}

impl WriteSourcePreflightBridge {
    pub(crate) fn new(runtime_health: RuntimeHealth) -> Self {
        Self {
            // Two permanently stalled filesystem requests remain observable
            // and fail closed without consuming Tokio workers or read-lane
            // capacity; a larger pool would only widen that stranded work.
            bridge: BoundedBlockingBridge::new(
                NonZeroUsize::new(2).expect("source preflight capacity is non-zero"),
                runtime_health,
            ),
        }
    }

    pub(crate) async fn preflight(
        &self,
        deadline: RequestDeadline,
        runtime: LocalServiceRuntime,
        request: WriteRequest,
    ) -> Result<WriteSourcePreflight, Error> {
        if matches!(request.message_source, SendMessageSource::Inline(_)) {
            return preflight_write_source_request(&runtime, &request);
        };
        let description = source_preflight_description(&request);
        self.bridge
            .run_with_policy(
                deadline,
                BlockingCompletionPolicy::AbandonResponseAtDeadline,
                BlockingStallCounter::WriteSourcePreflight,
                move || preflight_write_source_request(&runtime, &request),
            )
            .await
            .map_err(|error| source_preflight_error(&description, error))
    }
}

fn source_preflight_description(request: &WriteRequest) -> String {
    match &request.message_source {
        SendMessageSource::Template(source) => {
            format!("template {}", source.canonical_template_path.display())
        }
        SendMessageSource::File { path, .. } => format!("file {}", path.display()),
        SendMessageSource::Inline(_) => "inline message".to_owned(),
    }
}

fn source_preflight_error(description: &str, error: BlockingBridgeError) -> Error {
    match error {
        BlockingBridgeError::DeadlineBeforeStart => {
            atm_error::atm_daemon_unavailable_default(format!(
                "write source preflight for {description} did not start before the request deadline"
            ))
        }
        BlockingBridgeError::DeadlineAfterStart => {
            atm_error::atm_daemon_unavailable_default(format!(
                "write source preflight for {description} did not finish before the request deadline"
            ))
        }
        BlockingBridgeError::Closed => atm_error::atm_daemon_unavailable_default(
            "write source preflight bridge is shutting down",
        ),
        BlockingBridgeError::Join(source) => atm_error::atm_daemon_unavailable_default(
            "write source preflight task ended unexpectedly",
        )
        .with_source(source),
        BlockingBridgeError::Operation(error) => error,
    }
}

/// Reserves response encoding and loopback handoff time before a local
/// receiver hook begins.  A hook remains advisory after durable persistence;
/// it must never consume the daemon's final response budget.
pub(super) fn receiver_hook_deadline(deadline: RequestDeadline) -> Option<RequestDeadline> {
    deadline
        .remaining()
        .and_then(|remaining| remaining.checked_sub(RESPONSE_HANDOFF_GRACE))
        .filter(|remaining| !remaining.is_zero())
        .map(RequestDeadline::after)
}

impl ControlPathSyncBridge {
    pub(crate) fn new(capacity: NonZeroUsize, runtime_health: RuntimeHealth) -> Self {
        Self {
            bridge: BoundedBlockingBridge::new(capacity, runtime_health),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_clock(
        &mut self,
        clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
        deadline_at: std::time::Instant,
    ) {
        self.bridge.set_test_clock(clock, deadline_at);
    }

    #[cfg(test)]
    pub(crate) fn deadline_expired(&self, deadline: RequestDeadline) -> bool {
        self.bridge.remaining(deadline).is_none()
    }

    pub(crate) fn blocking_bridge(&self) -> &BoundedBlockingBridge {
        &self.bridge
    }

    pub(crate) async fn run<T, F>(&self, deadline: RequestDeadline, job: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, Error> + Send + 'static,
    {
        self.bridge
            .run_with_policy(
                deadline,
                BlockingCompletionPolicy::AwaitCompletion,
                BlockingStallCounter::CoreBridge,
                job,
            )
            .await
            .map_err(|error| match error {
                BlockingBridgeError::DeadlineBeforeStart => {
                    atm_error::atm_daemon_unavailable_default(
                        "request deadline expired before replacement blocking core operation",
                    )
                }
                BlockingBridgeError::DeadlineAfterStart => {
                    unreachable!("durable control work awaits completion")
                }
                BlockingBridgeError::Closed => atm_error::atm_daemon_unavailable_default(
                    "replacement blocking core bridge is shutting down",
                ),
                BlockingBridgeError::Join(source) => atm_error::from_code_with_defaults(
                    atm_error::ATM_INTERNAL_ERROR,
                    "replacement storage write task ended unexpectedly",
                )
                .with_source(source),
                BlockingBridgeError::Operation(error) => error,
            })
    }
}

/// Receiver-hook work that a peer response does not wait for.
///
/// A peer write is acknowledged as soon as the message is durably persisted,
/// so its receiver hook (a tmux nudge, a graft handoff) cannot run on the
/// response path without risking the caller's absolute request budget. The
/// hook is therefore detached from the response but never unobserved: every
/// warning it produces is logged with the originating request id and counted
/// on `RuntimeHealth`, and daemon shutdown drains whatever is still in
/// flight instead of abandoning it mid-emission.
#[derive(Clone, Default)]
pub(crate) struct DetachedReceivedHooks {
    tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl DetachedReceivedHooks {
    pub(crate) fn observe<F>(&self, runtime_health: RuntimeHealth, request_id: RequestId, hook: F)
    where
        F: Future<Output = Vec<WarningEntry>> + Send + 'static,
    {
        let task = tokio::spawn(async move {
            for warning in hook.await {
                runtime_health.record_detached_received_hook_warning();
                tracing::warn!(
                    subsystem = "atm_http_runtime.received_hook",
                    action = "peer_received_hook",
                    outcome = "warning",
                    %request_id,
                    code = ?warning.code,
                    detail = %warning.message,
                    "receiver hook reported a warning after the peer write was durably persisted"
                );
            }
        });
        let mut tasks = self.lock();
        tasks.retain(|task| !task.is_finished());
        tasks.push(task);
    }

    /// Awaits every in-flight detached hook, bounded by `deadline`.
    ///
    /// Tasks that outlive the bound stay detached: this drain must not delay
    /// daemon shutdown past its own budget.
    pub(crate) async fn drain(&self, deadline: std::time::Duration) {
        let pending = std::mem::take(&mut *self.lock());
        let _timed_out = tokio::time::timeout(deadline, async {
            for task in pending {
                let _joined = task.await;
            }
        })
        .await;
    }

    /// The registry holds only `JoinHandle`s and nothing under this guard can
    /// panic, so a poisoned lock would mean an unrelated invariant already
    /// broke; surfacing it is correct.
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<tokio::task::JoinHandle<()>>> {
        self.tasks
            .lock()
            .expect("detached received-hook registry is never held across a panic")
    }
}

pub(super) fn append_warnings(outcome: &mut WriteOutcome, warnings: Vec<WarningEntry>) {
    match outcome {
        WriteOutcome::Sent(outcome) => outcome.warnings.extend(warnings),
        WriteOutcome::Acknowledged(outcome) => outcome.warnings.extend(warnings),
    }
}

pub(super) fn write_response(outcome: WriteOutcome) -> ResponseEnvelope {
    match outcome {
        WriteOutcome::Sent(outcome) => ResponseEnvelope::Send(SendResponseEnvelope::Sent(outcome)),
        WriteOutcome::Acknowledged(outcome) => {
            ResponseEnvelope::Send(SendResponseEnvelope::Acknowledged(outcome))
        }
    }
}

pub(super) fn hook_warning(error: Error) -> WarningEntry {
    WarningEntry::with_code(
        error.code(),
        format!("message received successfully, but its receiver hook did not run: {error}"),
        Some("inspect the receiver hook endpoint or harness, then continue normally"),
    )
}

pub(super) fn validate_roster_member(
    runtime: &LocalServiceRuntime,
    team: &TeamName,
    agent: &AgentName,
) -> Result<(), Error> {
    if runtime.load_roster_member(team, agent).is_none() {
        return Err(atm_error::atm_agent_not_found(
            agent.as_str(),
            team.as_str(),
        ));
    }
    Ok(())
}

pub(super) fn require_local_ingress(
    ingress: AuthenticatedIngress,
    message: &str,
) -> Result<(), Error> {
    if ingress != AuthenticatedIngress::Local {
        return Err(atm_error::atm_message_validation_failed_default(message));
    }
    Ok(())
}

#[cfg(test)]
mod deadline_precision_tests {
    use super::{BoundedBlockingBridge, RequestDeadline, RuntimeHealth};
    use std::{
        num::NonZeroUsize,
        sync::Arc,
        time::{Duration, Instant},
    };

    #[test]
    fn controlled_deadline_preserves_submillisecond_precision() {
        let now = Instant::now();
        let mut bridge =
            BoundedBlockingBridge::new(NonZeroUsize::new(1).unwrap(), RuntimeHealth::default());
        for duration in [
            Duration::from_nanos(1),
            Duration::from_micros(999),
            Duration::from_millis(1),
        ] {
            bridge.set_test_clock(Arc::new(move || now), now + duration);
            assert_eq!(
                bridge.remaining(RequestDeadline::after_at(now, duration)),
                Some(duration)
            );
        }
        bridge.set_test_clock(Arc::new(move || now), now);
        assert_eq!(
            bridge.remaining(RequestDeadline::after_at(now, Duration::ZERO)),
            None
        );
        bridge.set_test_clock(Arc::new(move || now), now - Duration::from_nanos(1));
        assert_eq!(
            bridge.remaining(RequestDeadline::after_at(
                now - Duration::from_nanos(1),
                Duration::ZERO
            )),
            None
        );
    }
}
