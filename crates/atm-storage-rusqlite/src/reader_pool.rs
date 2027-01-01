//! Shared bounded substrate for all SQLite read lanes.
//!
//! A lane owns independent defensive read-only connections. The workers are
//! deliberately OS threads because rusqlite connections are thread-affine, but
//! Tokio callers only await bounded channels and oneshots: normal read fan-out
//! never passes through a global blocking bridge.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use atm_storage::ReadLaneError;

use rusqlite::{Connection, InterruptHandle};
use sc_error::Error;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::bounded_submit::{DequeueSignal, SubmitError, submit_bounded};
use crate::shared_db::SharedDbTarget;
use crate::shared_db_reader_lanes::open_read_connection_for_target;

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerStatus {
    Ready = 0,
    Quarantined = 1,
}

impl WorkerStatus {
    fn load(source: &AtomicUsize) -> Self {
        match source.load(Ordering::Acquire) {
            value if value == Self::Ready as usize => Self::Ready,
            value if value == Self::Quarantined as usize => Self::Quarantined,
            value => unreachable!("invalid reader worker status {value}"),
        }
    }

    fn compare_exchange(source: &AtomicUsize, current: Self, next: Self) -> Result<usize, usize> {
        source.compare_exchange(
            current as usize,
            next as usize,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RequestId(usize);

impl RequestId {
    const NONE: usize = usize::MAX;

    fn next(source: &AtomicUsize) -> Self {
        Self(source.fetch_add(1, Ordering::Relaxed))
    }

    fn is_active(source: &AtomicUsize, expected: Self) -> bool {
        source.load(Ordering::Acquire) == expected.0
    }

    fn activate(self, source: &AtomicUsize) {
        source.store(self.0, Ordering::Release);
    }

    fn clear(source: &AtomicUsize) {
        source.store(Self::NONE, Ordering::Release);
    }
}

/// Snapshot of the per-lane counters. This is intentionally a value object so
/// observability can sample it without holding a worker or SQLite connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderLaneMetricsSnapshot {
    pub lane: &'static str,
    pub queue_depth: usize,
    pub saturated: u64,
    pub in_flight: usize,
    pub wait_nanos: u64,
    pub execution_nanos: u64,
    pub expired_in_queue: u64,
    pub interrupted_while_active: u64,
    pub quarantined: u64,
    pub current_quarantined_workers: usize,
    pub retired_replaced_workers: u64,
    pub quarantine_exhausted_rejections: u64,
    pub pool_size: usize,
}

#[derive(Debug)]
struct ReaderLaneMetrics {
    lane: &'static str,
    queue_depth: AtomicUsize,
    saturated: AtomicU64,
    in_flight: AtomicUsize,
    wait_nanos: AtomicU64,
    execution_nanos: AtomicU64,
    expired_in_queue: AtomicU64,
    interrupted_while_active: AtomicU64,
    quarantined: AtomicU64,
    current_quarantined_workers: AtomicUsize,
    retired_replaced_workers: AtomicU64,
    quarantine_exhausted_rejections: AtomicU64,
    pool_size: AtomicUsize,
}

impl ReaderLaneMetrics {
    fn new(lane: &'static str, pool_size: usize) -> Self {
        Self {
            lane,
            queue_depth: AtomicUsize::new(0),
            saturated: AtomicU64::new(0),
            in_flight: AtomicUsize::new(0),
            wait_nanos: AtomicU64::new(0),
            execution_nanos: AtomicU64::new(0),
            expired_in_queue: AtomicU64::new(0),
            interrupted_while_active: AtomicU64::new(0),
            quarantined: AtomicU64::new(0),
            current_quarantined_workers: AtomicUsize::new(0),
            retired_replaced_workers: AtomicU64::new(0),
            quarantine_exhausted_rejections: AtomicU64::new(0),
            pool_size: AtomicUsize::new(pool_size),
        }
    }

    fn snapshot(&self) -> ReaderLaneMetricsSnapshot {
        ReaderLaneMetricsSnapshot {
            lane: self.lane,
            queue_depth: self.queue_depth.load(Ordering::Relaxed),
            saturated: self.saturated.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            wait_nanos: self.wait_nanos.load(Ordering::Relaxed),
            execution_nanos: self.execution_nanos.load(Ordering::Relaxed),
            expired_in_queue: self.expired_in_queue.load(Ordering::Relaxed),
            interrupted_while_active: self.interrupted_while_active.load(Ordering::Relaxed),
            quarantined: self.quarantined.load(Ordering::Relaxed),
            current_quarantined_workers: self.current_quarantined_workers.load(Ordering::Relaxed),
            retired_replaced_workers: self.retired_replaced_workers.load(Ordering::Relaxed),
            quarantine_exhausted_rejections: self
                .quarantine_exhausted_rejections
                .load(Ordering::Relaxed),
            pool_size: self.pool_size.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone)]
pub(crate) struct ReaderPool {
    inner: Arc<PoolInner>,
    // This Arc is owned only by public ReaderPool handles, unlike `inner`,
    // which short-lived watchdogs may retain. Its Drop runs with Arc's atomic
    // last-owner semantics, so it shuts down readers exactly once.
    _ownership: Arc<PoolShutdownGuard>,
}

/// Bounded knobs for the one shared SQLite read pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReaderPoolConfig {
    pub(crate) pool_size: NonZeroUsize,
    pub(crate) queue_depth: NonZeroUsize,
    pub(crate) interrupt_grace: Duration,
    pub(crate) request_deadline: Duration,
    pub(crate) shutdown_join_deadline: Duration,
    pub(crate) max_quarantined: NonZeroUsize,
    /// Tool-class reads reserve fewer slots than the full shared pool. Agent
    /// reads deliberately do not consume this budget and may use all workers.
    pub(crate) tool_class_max_in_flight: usize,
}

impl ReaderPoolConfig {
    pub(crate) const fn shared_defaults() -> Self {
        Self {
            pool_size: NonZeroUsize::new(8).expect("non-zero shared read pool size"),
            queue_depth: NonZeroUsize::new(32).expect("non-zero shared read queue depth"),
            interrupt_grace: Duration::from_millis(250),
            request_deadline: Duration::from_secs(10),
            shutdown_join_deadline: Duration::from_secs(5),
            max_quarantined: NonZeroUsize::new(8).expect("non-zero shared read quarantine budget"),
            tool_class_max_in_flight: 6,
        }
    }
}

pub(crate) const DEFAULT_MAX_READER_CONNECTIONS: NonZeroUsize =
    NonZeroUsize::new(32).expect("non-zero maximum reader connections");

/// The one composition-owned shared-read-pool configuration surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SharedReadPoolConfig {
    pub(crate) pool: ReaderPoolConfig,
    pub(crate) max_connections: NonZeroUsize,
}

impl Default for SharedReadPoolConfig {
    fn default() -> Self {
        Self {
            pool: ReaderPoolConfig::shared_defaults(),
            max_connections: DEFAULT_MAX_READER_CONNECTIONS,
        }
    }
}

impl SharedReadPoolConfig {
    pub(crate) fn validate(self) -> Result<(), Error> {
        validate_connection_budget(self.pool, self.max_connections)
    }
}

pub(crate) fn validate_connection_budget(
    pool: ReaderPoolConfig,
    max_connections: NonZeroUsize,
) -> Result<(), Error> {
    let worst_case = 1usize
        .saturating_add(pool.pool_size.get())
        .saturating_add(pool.max_quarantined.get())
        .saturating_add(1); // analyst RO connection
    if pool.max_quarantined > pool.pool_size
        || pool.tool_class_max_in_flight >= pool.pool_size.get()
        || worst_case > max_connections.get()
    {
        return Err(atm_error::atm_message_validation_failed_default(format!(
            "SQLite shared reader connection budget is invalid: writer=1, read_pool={}, read_max_quarantined={}, tool_class_max_in_flight={}, analyst=1, total={worst_case}, max_connections={max_connections}",
            pool.pool_size.get(),
            pool.max_quarantined.get(),
            pool.tool_class_max_in_flight,
        )));
    }
    Ok(())
}

struct PoolInner {
    lane: &'static str,
    target: Arc<SharedDbTarget>,
    config: ReaderPoolConfig,
    queue_per_worker: usize,
    workers: Mutex<WorkerRegistry>,
    shutting_down: AtomicBool,
    next_worker_index: AtomicUsize,
    next_worker_id: AtomicUsize,
    next_request: AtomicUsize,
    tool_class_slots: Arc<Semaphore>,
    tool_class_release: Arc<DequeueSignal>,
    metrics: Arc<ReaderLaneMetrics>,
    #[cfg(test)]
    deadline_policy: Mutex<Option<Duration>>,
    #[cfg(test)]
    lifecycle_events: Mutex<Option<tokio::sync::mpsc::UnboundedSender<WorkerLifecycleEvent>>>,
    #[cfg(test)]
    worker_exit_count: Arc<AtomicUsize>,
    #[cfg(test)]
    shutdown_count: AtomicUsize,
}

struct PoolShutdownGuard {
    inner: Arc<PoolInner>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerLifecycleEvent {
    Quarantined,
    RetiredReplaced,
}

struct Worker {
    id: usize,
    sender: tokio::sync::mpsc::Sender<WorkerMessage>,
    interrupt: Arc<InterruptHandle>,
    state: Arc<WorkerState>,
    handle: thread::JoinHandle<()>,
}

struct WorkerRegistry {
    active: Vec<Worker>,
    retired: Vec<thread::JoinHandle<()>>,
}

struct WorkerState {
    status: AtomicUsize,
    active: AtomicBool,
    active_request: AtomicUsize,
    dequeue: DequeueSignal,
}

struct WorkerReservation {
    id: usize,
    sender: tokio::sync::mpsc::Sender<WorkerMessage>,
    interrupt: Arc<InterruptHandle>,
    state: Arc<WorkerState>,
}

struct ToolClassPermit {
    permit: Option<OwnedSemaphorePermit>,
    release: Arc<DequeueSignal>,
}

impl Drop for ToolClassPermit {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.release.notify();
    }
}

struct Request {
    id: RequestId,
    queued_at: Instant,
    deadline: Instant,
    _tool_class_slot: Option<ToolClassPermit>,
    run: Box<ReaderJob>,
}

enum WorkerMessage {
    Request(Request),
    Shutdown,
}

type ReaderJob = dyn FnOnce(&Connection, &SharedDbTarget, RequestDisposition) + Send;

enum RequestDisposition {
    Execute,
    ExpiredInQueue,
    Rejected(ReadLaneError),
}

fn execute_request<T, F>(
    connection: &Connection,
    target: &SharedDbTarget,
    disposition: RequestDisposition,
    deadline: Duration,
    operation: F,
) -> Result<T, ReadLaneError>
where
    F: FnOnce(&Connection, &SharedDbTarget) -> Result<T, ReadLaneError>,
{
    match disposition {
        RequestDisposition::Execute => operation(connection, target),
        RequestDisposition::ExpiredInQueue => Err(deadline_expired("waiting in queue", deadline)),
        RequestDisposition::Rejected(error) => Err(error),
    }
}

impl std::fmt::Debug for ReaderPool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReaderPool")
            .field("lane", &self.inner.lane)
            .field("worker_count", &self.inner.worker_count())
            .finish_non_exhaustive()
    }
}

impl ReaderPool {
    pub(crate) fn start(
        lane: &'static str,
        target: Arc<SharedDbTarget>,
        config: ReaderPoolConfig,
    ) -> Result<Self, Error> {
        if config.max_quarantined > config.pool_size
            || config.tool_class_max_in_flight >= config.pool_size.get()
        {
            return Err(atm_error::atm_message_validation_failed_default(format!(
                "SQLite {lane} reader pool requires max_quarantined <= pool_size and tool_class_max_in_flight < pool_size"
            )));
        }
        let inner = Arc::new(PoolInner {
            lane,
            target,
            queue_per_worker: config.queue_depth.get().div_ceil(config.pool_size.get()),
            config,
            workers: Mutex::new(WorkerRegistry {
                active: Vec::with_capacity(config.pool_size.get()),
                retired: Vec::new(),
            }),
            shutting_down: AtomicBool::new(false),
            next_worker_index: AtomicUsize::new(0),
            next_worker_id: AtomicUsize::new(config.pool_size.get()),
            next_request: AtomicUsize::new(0),
            tool_class_slots: Arc::new(Semaphore::new(config.tool_class_max_in_flight)),
            tool_class_release: Arc::new(DequeueSignal::new()),
            metrics: Arc::new(ReaderLaneMetrics::new(lane, config.pool_size.get())),
            #[cfg(test)]
            deadline_policy: Mutex::new(None),
            #[cfg(test)]
            lifecycle_events: Mutex::new(None),
            #[cfg(test)]
            worker_exit_count: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            shutdown_count: AtomicUsize::new(0),
        });
        let pool = Self {
            _ownership: Arc::new(PoolShutdownGuard {
                inner: Arc::clone(&inner),
            }),
            inner,
        };
        for worker_id in 0..config.pool_size.get() {
            pool.inner.spawn_worker(worker_id)?;
        }
        Ok(pool)
    }

    pub(crate) fn metrics(&self) -> ReaderLaneMetricsSnapshot {
        self.inner.metrics.snapshot()
    }

    pub(crate) async fn submit<T, F>(
        &self,
        deadline: Duration,
        operation: F,
    ) -> Result<T, ReadLaneError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, &SharedDbTarget) -> Result<T, ReadLaneError> + Send + 'static,
    {
        self.submit_with_class(deadline, None, operation).await
    }

    pub(crate) async fn submit_tool<T, F>(
        &self,
        deadline: Duration,
        operation: F,
    ) -> Result<T, ReadLaneError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, &SharedDbTarget) -> Result<T, ReadLaneError> + Send + 'static,
    {
        let deadline = self.deadline_budget(deadline);
        let expires_at = deadline_at(deadline)?;
        let remaining = expires_at.saturating_duration_since(Instant::now());
        let permit = tokio::time::timeout(
            remaining,
            Arc::clone(&self.inner.tool_class_slots).acquire_owned(),
        )
        .await
        .map_err(|_| deadline_expired("waiting for tool read capacity", deadline))?
        .map_err(|_| ReadLaneError::Unavailable {
            message: "tool read capacity closed".to_owned(),
        })?;
        self.submit_with_class_at(
            expires_at,
            deadline,
            Some(self.tool_class_permit(permit)),
            operation,
        )
        .await
    }

    fn tool_class_permit(&self, permit: OwnedSemaphorePermit) -> ToolClassPermit {
        ToolClassPermit {
            permit: Some(permit),
            release: Arc::clone(&self.inner.tool_class_release),
        }
    }

    async fn submit_with_class<T, F>(
        &self,
        deadline: Duration,
        tool_class_slot: Option<ToolClassPermit>,
        operation: F,
    ) -> Result<T, ReadLaneError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, &SharedDbTarget) -> Result<T, ReadLaneError> + Send + 'static,
    {
        let deadline = self.deadline_budget(deadline);
        self.submit_with_class_at(deadline_at(deadline)?, deadline, tool_class_slot, operation)
            .await
    }

    async fn submit_with_class_at<T, F>(
        &self,
        expires_at: Instant,
        deadline: Duration,
        tool_class_slot: Option<ToolClassPermit>,
        operation: F,
    ) -> Result<T, ReadLaneError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, &SharedDbTarget) -> Result<T, ReadLaneError> + Send + 'static,
    {
        let reservation = self.reserve_worker()?;
        let request_id = RequestId::next(&self.inner.next_request);
        let (reply, response) = tokio::sync::oneshot::channel();
        let request = Request {
            id: request_id,
            queued_at: Instant::now(),
            deadline: expires_at,
            _tool_class_slot: tool_class_slot,
            run: Box::new(move |connection, target, disposition| {
                let result = execute_request(connection, target, disposition, deadline, operation);
                let _ = reply.send(result);
            }),
        };
        self.inner
            .metrics
            .queue_depth
            .fetch_add(1, Ordering::Relaxed);
        let remaining = expires_at.saturating_duration_since(Instant::now());
        match tokio::time::timeout(
            remaining,
            reservation.sender.send(WorkerMessage::Request(request)),
        )
        .await
        {
            Err(_) => {
                self.inner
                    .metrics
                    .queue_depth
                    .fetch_sub(1, Ordering::Relaxed);
                self.inner
                    .metrics
                    .expired_in_queue
                    .fetch_add(1, Ordering::Relaxed);
                return Err(deadline_expired("waiting in queue", deadline));
            }
            Ok(Err(_)) => {
                self.inner
                    .metrics
                    .queue_depth
                    .fetch_sub(1, Ordering::Relaxed);
                return Err(ReadLaneError::Unavailable {
                    message: "reader worker stopped".to_owned(),
                });
            }
            Ok(Ok(())) => {}
        }
        let remaining = expires_at.saturating_duration_since(Instant::now());
        self.await_response(response, remaining, reservation, request_id, deadline)
            .await
    }

    async fn await_response<T>(
        &self,
        response: tokio::sync::oneshot::Receiver<Result<T, ReadLaneError>>,
        remaining: Duration,
        reservation: WorkerReservation,
        request_id: RequestId,
        deadline: Duration,
    ) -> Result<T, ReadLaneError>
    where
        T: Send + 'static,
    {
        let response = tokio::time::timeout(remaining, response).await.ok();
        match response {
            None => Err(self.expire_waiting_request(reservation, request_id, deadline)),
            Some(Err(_)) => Err(ReadLaneError::Unavailable {
                message: "reader worker closed its reply channel".to_owned(),
            }),
            Some(Ok(result)) => result,
        }
    }

    pub(crate) fn submit_tool_blocking<T, F>(
        &self,
        deadline: Duration,
        operation: F,
    ) -> Result<T, ReadLaneError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, &SharedDbTarget) -> Result<T, ReadLaneError> + Send + 'static,
    {
        let deadline = self.deadline_budget(deadline);
        let expires_at = deadline_at(deadline)?;
        let signal = &self.inner.tool_class_release;
        let permit = loop {
            let generation = signal.generation();
            match Arc::clone(&self.inner.tool_class_slots).try_acquire_owned() {
                Ok(permit) => break permit,
                Err(tokio::sync::TryAcquireError::Closed) => {
                    return Err(ReadLaneError::Unavailable {
                        message: "tool read capacity closed".to_owned(),
                    });
                }
                Err(tokio::sync::TryAcquireError::NoPermits) if Instant::now() >= expires_at => {
                    return Err(deadline_expired("waiting for tool read capacity", deadline));
                }
                Err(tokio::sync::TryAcquireError::NoPermits) => {
                    signal.wait_for_change(generation, expires_at);
                }
            }
        };
        self.submit_blocking_with_class_at(
            expires_at,
            deadline,
            Some(self.tool_class_permit(permit)),
            operation,
        )
    }

    /// Submits a synchronous compatibility read through the shared pool.
    ///
    /// Older sealed storage contracts are synchronous, but their pure reads
    /// must still never borrow the serial writer connection. This path keeps
    /// the same bounded queue and deadline behavior as async agent reads.
    pub(crate) fn submit_blocking<T, F>(
        &self,
        deadline: Duration,
        operation: F,
    ) -> Result<T, ReadLaneError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, &SharedDbTarget) -> Result<T, ReadLaneError> + Send + 'static,
    {
        let deadline = self.deadline_budget(deadline);
        self.submit_blocking_with_class_at(deadline_at(deadline)?, deadline, None, operation)
    }

    pub(crate) fn request_deadline(&self) -> Duration {
        self.inner.config.request_deadline
    }

    #[cfg(test)]
    pub(crate) fn use_completion_guard_for_test(&self) {
        *self
            .inner
            .deadline_policy
            .lock()
            .expect("reader deadline policy lock") = Some(atm_storage::testing::HANG_GUARD);
    }

    fn deadline_budget(&self, requested: Duration) -> Duration {
        #[cfg(test)]
        if let Some(guard) = *self
            .inner
            .deadline_policy
            .lock()
            .expect("reader deadline policy lock")
        {
            return if requested.is_zero() {
                requested
            } else {
                guard
            };
        }
        requested
    }

    fn submit_blocking_with_class_at<T, F>(
        &self,
        expires_at: Instant,
        deadline: Duration,
        tool_class_slot: Option<ToolClassPermit>,
        operation: F,
    ) -> Result<T, ReadLaneError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, &SharedDbTarget) -> Result<T, ReadLaneError> + Send + 'static,
    {
        let reservation = self.reserve_worker()?;
        let request_id = RequestId::next(&self.inner.next_request);
        let (reply, response) = mpsc::sync_channel(1);
        let request = Request {
            id: request_id,
            queued_at: Instant::now(),
            deadline: expires_at,
            _tool_class_slot: tool_class_slot,
            run: Box::new(move |connection, target, disposition| {
                let result = execute_request(connection, target, disposition, deadline, operation);
                let _ = reply.send(result);
            }),
        };
        self.enqueue_request(&reservation, request, expires_at, deadline)?;
        self.wait_for_blocking_response(response, reservation, request_id, expires_at, deadline)
    }

    fn wait_for_blocking_response<T>(
        &self,
        response: mpsc::Receiver<Result<T, ReadLaneError>>,
        reservation: WorkerReservation,
        request_id: RequestId,
        expires_at: Instant,
        deadline: Duration,
    ) -> Result<T, ReadLaneError> {
        response
            .recv_timeout(expires_at.saturating_duration_since(Instant::now()))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => {
                    self.expire_waiting_request(reservation, request_id, deadline)
                }
                mpsc::RecvTimeoutError::Disconnected => ReadLaneError::Unavailable {
                    message: "reader worker closed its reply channel".to_owned(),
                },
            })?
    }

    /// Pushes `request` onto the worker's bounded queue, retrying until the
    /// deadline elapses or the queue accepts the request.
    fn enqueue_request(
        &self,
        reservation: &WorkerReservation,
        request: Request,
        expires_at: Instant,
        deadline: Duration,
    ) -> Result<(), ReadLaneError> {
        let metrics = &self.inner.metrics;
        metrics.queue_depth.fetch_add(1, Ordering::Relaxed);
        let Err(error) = submit_bounded(
            &reservation.sender,
            &reservation.state.dequeue,
            WorkerMessage::Request(request),
            expires_at,
        ) else {
            return Ok(());
        };
        metrics.queue_depth.fetch_sub(1, Ordering::Relaxed);
        Err(match error {
            SubmitError::Saturated(_) => {
                metrics.saturated.fetch_add(1, Ordering::Relaxed);
                ReadLaneError::Saturated {
                    reason: "bounded reader queue is full",
                }
            }
            SubmitError::DeadlineExpired(_) => {
                metrics.expired_in_queue.fetch_add(1, Ordering::Relaxed);
                deadline_expired("waiting in queue", deadline)
            }
            SubmitError::Closed(_) => ReadLaneError::Unavailable {
                message: "reader worker stopped".to_owned(),
            },
        })
    }

    fn reserve_worker(&self) -> Result<WorkerReservation, ReadLaneError> {
        self.inner.reserve_worker()
    }

    fn schedule_quarantine(&self, reservation: WorkerReservation, request_id: RequestId) {
        let grace = self.inner.config.interrupt_grace;
        let pool = Arc::clone(&self.inner);
        thread::spawn(move || {
            // A watchdog is exceptional cleanup, not a Tokio request task.
            // Park gives the thread no runnable work during its grace delay.
            thread::park_timeout(grace);
            if !pool.shutting_down.load(Ordering::Acquire)
                && reservation.state.active.load(Ordering::Acquire)
                && RequestId::is_active(&reservation.state.active_request, request_id)
            {
                pool.quarantine_if_still_active(reservation.id, request_id);
            }
        });
    }

    fn expire_waiting_request(
        &self,
        reservation: WorkerReservation,
        request_id: RequestId,
        deadline: Duration,
    ) -> ReadLaneError {
        if reservation.state.active.load(Ordering::Acquire)
            && RequestId::is_active(&reservation.state.active_request, request_id)
        {
            reservation.interrupt.interrupt();
            self.inner
                .metrics
                .interrupted_while_active
                .fetch_add(1, Ordering::Relaxed);
            self.schedule_quarantine(reservation, request_id);
            deadline_expired("executing active query", deadline)
        } else {
            self.inner
                .metrics
                .expired_in_queue
                .fetch_add(1, Ordering::Relaxed);
            deadline_expired("waiting in queue", deadline)
        }
    }
}

impl Drop for PoolShutdownGuard {
    fn drop(&mut self) {
        self.inner.shutdown_and_join();
    }
}

fn deadline_at(deadline: Duration) -> Result<Instant, ReadLaneError> {
    Instant::now()
        .checked_add(deadline)
        .ok_or_else(|| deadline_expired("computing reader deadline", deadline))
}

fn deadline_expired(stage: &'static str, budget: Duration) -> ReadLaneError {
    let budget_ms = u64::try_from(budget.as_millis()).unwrap_or(u64::MAX);
    ReadLaneError::DeadlineExpired {
        stage,
        budget_ms,
        // The reader pool emits this only at the request deadline.  Report
        // the total instead of an inferred remaining duration so operators
        // can compare it directly with the configured request budget.
        elapsed_ms: budget_ms,
    }
}

impl PoolInner {
    fn worker_count(&self) -> usize {
        self.workers.lock().expect("reader pool lock").active.len()
    }

    fn spawn_worker(self: &Arc<Self>, id: usize) -> Result<(), Error> {
        // Hold the registry lock through registration so shutdown either sees
        // this worker's handle or prevents it from being created at all.
        let mut workers = self.workers.lock().expect("reader pool lock");
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(atm_error::atm_daemon_unavailable_default(format!(
                "SQLite {} reader pool is shutting down",
                self.lane
            )));
        }
        let connection = open_read_connection_for_target(self.target.as_ref())?;
        let interrupt = Arc::new(connection.get_interrupt_handle());
        let (sender, receiver) = tokio::sync::mpsc::channel(self.queue_per_worker);
        let state = Arc::new(WorkerState {
            status: AtomicUsize::new(WorkerStatus::Ready as usize),
            active: AtomicBool::new(false),
            active_request: AtomicUsize::new(RequestId::NONE),
            dequeue: DequeueSignal::new(),
        });
        let weak = Arc::downgrade(self);
        let worker_state = Arc::clone(&state);
        let worker_metrics = Arc::clone(&self.metrics);
        let worker_target = Arc::clone(&self.target);
        let lane = self.lane;
        #[cfg(test)]
        let worker_exit_count = Arc::clone(&self.worker_exit_count);
        let handle = thread::Builder::new()
            .name(format!("atm-sqlite-{lane}-reader-{id}"))
            .spawn(move || {
                let retired = run_worker(
                    connection,
                    Arc::clone(&worker_target),
                    receiver,
                    worker_state,
                    worker_metrics,
                );
                // The SQLite connection has to be dropped before a replacement
                // exists; this is the quarantine lifecycle's hard resource cap.
                if retired && let Some(pool) = Weak::upgrade(&weak) {
                    pool.retire_and_replace(id);
                }
                #[cfg(test)]
                worker_exit_count.fetch_add(1, Ordering::Relaxed);
            })
            .map_err(|error| {
                atm_error::atm_daemon_unavailable_default(format!(
                    "failed to start SQLite {lane} reader worker {id}: {error}"
                ))
            })?;
        workers.active.push(Worker {
            id,
            sender,
            interrupt,
            state,
            handle,
        });
        Ok(())
    }

    fn reserve_worker(&self) -> Result<WorkerReservation, ReadLaneError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(ReadLaneError::Unavailable {
                message: "reader pool is shutting down".to_owned(),
            });
        }
        let workers = self.workers.lock().expect("reader pool lock");
        let quarantined = workers
            .active
            .iter()
            .filter(|worker| WorkerStatus::load(&worker.state.status) == WorkerStatus::Quarantined)
            .count();
        if quarantined >= self.config.max_quarantined.get() {
            self.metrics
                .quarantine_exhausted_rejections
                .fetch_add(1, Ordering::Relaxed);
            self.metrics.saturated.fetch_add(1, Ordering::Relaxed);
            return Err(ReadLaneError::Saturated {
                reason: "reader quarantine budget exhausted",
            });
        }
        let count = workers.active.len();
        if count == 0 {
            return Err(ReadLaneError::Unavailable {
                message: "reader pool has no workers".to_owned(),
            });
        }
        let start = self.next_worker_index.fetch_add(1, Ordering::Relaxed);
        for offset in 0..count {
            let worker = &workers.active[(start + offset) % count];
            if WorkerStatus::load(&worker.state.status) == WorkerStatus::Ready
                && !worker.sender.is_closed()
                && worker.sender.capacity() > 0
            {
                return Ok(WorkerReservation {
                    id: worker.id,
                    sender: worker.sender.clone(),
                    interrupt: Arc::clone(&worker.interrupt),
                    state: Arc::clone(&worker.state),
                });
            }
        }
        self.metrics.saturated.fetch_add(1, Ordering::Relaxed);
        Err(ReadLaneError::Saturated {
            reason: "all bounded reader queues are full",
        })
    }

    fn quarantine_if_still_active(&self, worker_id: usize, request_id: RequestId) {
        let workers = self.workers.lock().expect("reader pool lock");
        let Some(worker) = workers.active.iter().find(|worker| worker.id == worker_id) else {
            return;
        };
        if !worker.state.active.load(Ordering::Acquire)
            || !RequestId::is_active(&worker.state.active_request, request_id)
        {
            return;
        }
        let existing = workers
            .active
            .iter()
            .filter(|candidate| {
                WorkerStatus::load(&candidate.state.status) == WorkerStatus::Quarantined
            })
            .count();
        if existing >= self.config.max_quarantined.get() {
            return;
        }
        if WorkerStatus::compare_exchange(
            &worker.state.status,
            WorkerStatus::Ready,
            WorkerStatus::Quarantined,
        )
        .is_ok()
        {
            self.metrics.quarantined.fetch_add(1, Ordering::Relaxed);
            self.metrics
                .current_quarantined_workers
                .fetch_add(1, Ordering::Relaxed);
            #[cfg(test)]
            self.emit_lifecycle_event(WorkerLifecycleEvent::Quarantined);
        }
    }

    fn retire_and_replace(self: &Arc<Self>, worker_id: usize) {
        let was_quarantined = {
            let mut workers = self.workers.lock().expect("reader pool lock");
            let Some(position) = workers
                .active
                .iter()
                .position(|worker| worker.id == worker_id)
            else {
                return;
            };
            let worker = workers.active.remove(position);
            let was_quarantined =
                WorkerStatus::load(&worker.state.status) == WorkerStatus::Quarantined;
            workers.retired.push(worker.handle);
            was_quarantined
        };
        if !was_quarantined {
            return;
        }
        self.metrics
            .current_quarantined_workers
            .fetch_sub(1, Ordering::Relaxed);
        self.metrics
            .retired_replaced_workers
            .fetch_add(1, Ordering::Relaxed);
        self.metrics.pool_size.fetch_sub(1, Ordering::Relaxed);
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let replacement_id = self.next_worker_id.fetch_add(1, Ordering::Relaxed);
        if self.spawn_worker(replacement_id).is_err() {
            // A failed respawn must not permanently ratchet the advertised
            // capacity downward; the retired worker was already removed.
            self.metrics.pool_size.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                worker_id,
                replacement_id,
                "reader worker replacement failed; capacity restored"
            );
            return;
        }
        self.metrics.pool_size.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        self.emit_lifecycle_event(WorkerLifecycleEvent::RetiredReplaced);
    }

    #[cfg(test)]
    fn emit_lifecycle_event(&self, event: WorkerLifecycleEvent) {
        if let Some(sender) = self
            .lifecycle_events
            .lock()
            .expect("reader lifecycle event lock")
            .as_ref()
        {
            let _ = sender.send(event);
        }
    }

    fn shutdown_and_join(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        #[cfg(test)]
        self.shutdown_count.fetch_add(1, Ordering::Relaxed);
        let (active, mut handles) = {
            let mut workers = self.workers.lock().expect("reader pool lock");
            (
                std::mem::take(&mut workers.active),
                std::mem::take(&mut workers.retired),
            )
        };
        for worker in &active {
            worker.interrupt.interrupt();
            match worker.sender.try_send(WorkerMessage::Shutdown) {
                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        lane = self.lane,
                        worker_id = worker.id,
                        "SQLite reader shutdown signal skipped because the bounded queue was full; relying on channel disconnect after queued work drains"
                    );
                }
            }
        }
        handles.extend(active.into_iter().map(|worker| worker.handle));
        self.join_workers(handles);
    }

    fn join_workers(&self, handles: Vec<thread::JoinHandle<()>>) {
        let deadline = Instant::now()
            .checked_add(self.config.shutdown_join_deadline)
            .unwrap_or_else(Instant::now);
        for handle in handles {
            if handle.thread().id() == thread::current().id() {
                tracing::warn!(
                    lane = self.lane,
                    "SQLite reader shutdown skipped a self-join; detaching worker handle"
                );
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                tracing::warn!(
                    lane = self.lane,
                    timeout_ms = self.config.shutdown_join_deadline.as_millis(),
                    "SQLite reader shutdown exceeded the bounded join deadline; detaching worker handle"
                );
                continue;
            }
            let (result_tx, result_rx) = mpsc::sync_channel(1);
            let join_helper = thread::spawn(move || {
                let _ = result_tx.send(handle.join());
            });
            match result_rx.recv_timeout(remaining) {
                Ok(Ok(())) => {
                    let _ = join_helper.join();
                }
                Ok(Err(_)) => {
                    let _ = join_helper.join();
                    tracing::warn!(
                        lane = self.lane,
                        "SQLite reader worker panicked while shutting down"
                    );
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    drop(join_helper);
                    tracing::warn!(
                        lane = self.lane,
                        timeout_ms = self.config.shutdown_join_deadline.as_millis(),
                        "SQLite reader shutdown exceeded the bounded join deadline; detaching join helper"
                    );
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = join_helper.join();
                    tracing::warn!(
                        lane = self.lane,
                        "SQLite reader join helper disconnected before reporting its worker result"
                    );
                }
            }
        }
    }

    #[cfg(test)]
    fn worker_exit_count(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.worker_exit_count)
    }

    #[cfg(test)]
    fn shutdown_count(&self) -> usize {
        self.shutdown_count.load(Ordering::Acquire)
    }
}

fn run_worker(
    connection: Connection,
    target: Arc<SharedDbTarget>,
    mut receiver: tokio::sync::mpsc::Receiver<WorkerMessage>,
    state: Arc<WorkerState>,
    metrics: Arc<ReaderLaneMetrics>,
) -> bool {
    while let Some(message) = receiver.blocking_recv() {
        state.dequeue.notify();
        let WorkerMessage::Request(request) = message else {
            return false;
        };
        let now = Instant::now();
        metrics
            .queue_depth
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |depth| {
                depth.checked_sub(1)
            })
            .ok();
        metrics.wait_nanos.fetch_add(
            u64::try_from(now.saturating_duration_since(request.queued_at).as_nanos())
                .unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        if WorkerStatus::load(&state.status) != WorkerStatus::Ready {
            (request.run)(
                &connection,
                target.as_ref(),
                RequestDisposition::Rejected(ReadLaneError::Saturated {
                    reason: "reader worker is quarantined",
                }),
            );
            continue;
        }
        if now >= request.deadline {
            metrics.expired_in_queue.fetch_add(1, Ordering::Relaxed);
            (request.run)(
                &connection,
                target.as_ref(),
                RequestDisposition::ExpiredInQueue,
            );
            continue;
        }
        request.id.activate(&state.active_request);
        state.active.store(true, Ordering::Release);
        metrics.in_flight.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        (request.run)(&connection, target.as_ref(), RequestDisposition::Execute);
        metrics.execution_nanos.fetch_add(
            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
        state.active.store(false, Ordering::Release);
        RequestId::clear(&state.active_request);
        if WorkerStatus::load(&state.status) == WorkerStatus::Quarantined {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_MAX_READER_CONNECTIONS, ReaderPool, ReaderPoolConfig, Request, RequestDisposition,
        RequestId, WorkerLifecycleEvent, WorkerMessage, deadline_at, validate_connection_budget,
    };
    use crate::shared_db::SharedDbTarget;
    use atm_storage::testing::HANG_GUARD;
    use std::num::NonZeroUsize;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::{Duration, Instant};

    static NEXT_TEST_POOL_ID: AtomicUsize = AtomicUsize::new(1);

    fn test_pool(config: ReaderPoolConfig) -> ReaderPool {
        ReaderPool::start(
            "test",
            Arc::new(SharedDbTarget::InMemory {
                uri: format!(
                    "file:reader-pool-test-{}?mode=memory&cache=shared",
                    NEXT_TEST_POOL_ID.fetch_add(1, Ordering::Relaxed)
                ),
            }),
            config,
        )
        .expect("reader pool")
    }

    fn test_config(
        pool_size: usize,
        queue_depth: usize,
        interrupt_grace: Duration,
        max_quarantined: usize,
    ) -> ReaderPoolConfig {
        ReaderPoolConfig {
            pool_size: NonZeroUsize::new(pool_size).expect("non-zero test pool size"),
            queue_depth: NonZeroUsize::new(queue_depth).expect("non-zero test queue depth"),
            interrupt_grace,
            request_deadline: Duration::from_secs(10),
            shutdown_join_deadline: Duration::from_secs(1),
            max_quarantined: NonZeroUsize::new(max_quarantined)
                .expect("non-zero test quarantine budget"),
            tool_class_max_in_flight: pool_size.saturating_sub(1),
        }
    }

    #[test]
    fn documented_default_connection_budget_is_within_the_cap() {
        validate_connection_budget(
            ReaderPoolConfig::shared_defaults(),
            DEFAULT_MAX_READER_CONNECTIONS,
        )
        .expect("1 writer + 8 shared reads + 8 quarantined + 1 analyst = 18");
    }

    #[test]
    fn shared_reader_default_deadline_is_config_owned() {
        let expected = Duration::from_secs(10);
        assert_eq!(
            ReaderPoolConfig::shared_defaults().request_deadline,
            expected,
        );
    }

    #[test]
    fn expired_submission_to_full_worker_queue_is_saturated() {
        let pool = test_pool(test_config(1, 1, Duration::from_millis(20), 1));
        let mut reservation = pool.reserve_worker().expect("reader worker");
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        assert!(sender.try_send(WorkerMessage::Shutdown).is_ok());
        reservation.sender = sender;
        let expires_at = Instant::now();
        let request = Request {
            id: RequestId::next(&pool.inner.next_request),
            queued_at: expires_at,
            deadline: expires_at,
            _tool_class_slot: None,
            run: Box::new(|_, _, _| panic!("saturated request must not execute")),
        };
        let error = pool
            .enqueue_request(&reservation, request, expires_at, Duration::ZERO)
            .expect_err("the worker queue is full");
        assert!(matches!(
            error,
            atm_storage::ReadLaneError::Saturated { .. }
        ));
    }

    #[test]
    fn unanswered_blocking_read_returns_the_typed_deadline() {
        let pool = test_pool(test_config(1, 1, Duration::from_millis(20), 1));
        let reservation = pool.reserve_worker().expect("reader worker");
        let (_reply, response) = mpsc::sync_channel::<Result<(), atm_storage::ReadLaneError>>(1);
        let id = RequestId::next(&pool.inner.next_request);
        let error = pool
            .wait_for_blocking_response(response, reservation, id, Instant::now(), Duration::ZERO)
            .expect_err("unanswered request must expire");
        assert_eq!(
            error,
            super::deadline_expired("waiting in queue", Duration::ZERO)
        );
        assert_eq!(pool.metrics().expired_in_queue, 1);
    }

    #[tokio::test]
    async fn saturated_tool_capacity_leaves_a_mailbox_worker_available() {
        let pool = test_pool(test_config(2, 2, Duration::from_millis(20), 1));
        let tool_pool = pool.clone();
        let (started, observed_start) = tokio::sync::oneshot::channel();
        let (release, proceed) = mpsc::channel();
        let active_tool = tokio::task::spawn_blocking(move || {
            tool_pool.submit_tool_blocking(HANG_GUARD, move |_, _| {
                started.send(()).expect("signal tool start");
                proceed.recv_timeout(HANG_GUARD).expect("release tool");
                Ok(())
            })
        });
        tokio::time::timeout(HANG_GUARD, observed_start)
            .await
            .expect("tool starts")
            .expect("start signal");
        let error =
            tokio::time::timeout(HANG_GUARD, pool.submit_tool(Duration::ZERO, |_, _| Ok(())))
                .await
                .expect("capacity rejection returns")
                .expect_err("tool capacity is full");
        assert_eq!(
            error,
            super::deadline_expired("waiting for tool read capacity", Duration::ZERO)
        );
        let answer = tokio::time::timeout(HANG_GUARD, pool.submit(HANG_GUARD, |_, _| Ok(42)))
            .await
            .expect("mailbox read finishes")
            .expect("mailbox capacity is available");
        assert_eq!(answer, 42);
        release.send(()).expect("release tool before joining");
        tokio::time::timeout(HANG_GUARD, active_tool)
            .await
            .expect("tool completes")
            .expect("join tool submitter")
            .expect("tool read succeeds");
    }

    #[test]
    fn synchronous_compatibility_reads_run_on_a_reader_worker() {
        let pool = test_pool(test_config(1, 1, Duration::from_millis(20), 1));
        let answer = pool
            .submit_blocking(Duration::from_secs(1), |connection, _| {
                connection
                    .query_row("SELECT 1;", [], |row| row.get::<_, i64>(0))
                    .map_err(|error| atm_storage::ReadLaneError::Unavailable {
                        message: error.to_string(),
                    })
            })
            .expect("bounded compatibility read");
        assert_eq!(answer, 1);
        assert_eq!(pool.metrics().lane, "test");
    }

    #[test]
    fn dropping_the_last_reader_pool_handle_joins_all_workers() {
        let pool = test_pool(test_config(2, 2, Duration::from_millis(20), 2));
        let exited = pool.inner.worker_exit_count();
        drop(pool);
        assert_eq!(
            exited.load(Ordering::Acquire),
            2,
            "pool drop must return only after every reader worker has exited"
        );
    }

    #[test]
    fn dropping_one_reader_pool_owner_keeps_workers_serving_until_the_last_owner_drops() {
        let pool = test_pool(test_config(2, 2, Duration::from_millis(20), 2));
        let surviving_owner = pool.clone();
        let exited = pool.inner.worker_exit_count();
        drop(pool);

        assert_eq!(
            exited.load(Ordering::Acquire),
            0,
            "dropping one owner must not begin worker shutdown"
        );
        assert_eq!(
            surviving_owner
                .submit_blocking(Duration::from_secs(1), |_, _| {
                    Ok::<_, atm_storage::ReadLaneError>("still-serving")
                })
                .expect("remaining owner keeps reader workers available"),
            "still-serving"
        );

        drop(surviving_owner);
        assert_eq!(
            exited.load(Ordering::Acquire),
            2,
            "dropping the final owner must join every reader worker"
        );
    }

    #[test]
    fn concurrent_last_reader_pool_drops_trigger_exactly_one_shutdown() {
        let pool = test_pool(test_config(2, 2, Duration::from_millis(20), 2));
        let other_owner = pool.clone();
        let exited = pool.inner.worker_exit_count();
        let shutdowns = Arc::clone(&pool.inner);
        let barrier = Arc::new(Barrier::new(2));

        std::thread::scope(|scope| {
            let first_barrier = Arc::clone(&barrier);
            scope.spawn(move || {
                first_barrier.wait();
                drop(pool);
            });
            let second_barrier = Arc::clone(&barrier);
            scope.spawn(move || {
                second_barrier.wait();
                drop(other_owner);
            });
        });

        assert_eq!(shutdowns.shutdown_count(), 1);
        assert_eq!(
            exited.load(Ordering::Acquire),
            2,
            "the atomic last-owner guard must join every worker after concurrent drops"
        );
    }

    #[test]
    fn connection_budget_fails_closed_and_names_each_contributor() {
        let error = validate_connection_budget(
            ReaderPoolConfig::shared_defaults(),
            NonZeroUsize::new(17).expect("non-zero maximum connections"),
        )
        .expect_err("18 shared-read connections must not fit under a cap of 17");
        let message = atm_error::render(&error);
        assert!(message.contains("read_pool=8"));
        assert!(message.contains("tool_class_max_in_flight=6"));
        assert!(message.contains("max_connections=17"));
    }

    #[test]
    fn unrepresentable_reader_deadline_fails_closed() {
        assert_eq!(
            deadline_at(Duration::MAX),
            Err(atm_storage::ReadLaneError::DeadlineExpired {
                stage: "computing reader deadline",
                budget_ms: u64::MAX,
                elapsed_ms: u64::MAX,
            })
        );
    }

    #[tokio::test]
    async fn two_reader_workers_execute_independent_queries_in_parallel() {
        let pool = test_pool(test_config(2, 2, Duration::from_millis(250), 2));
        let (left_arrived_tx, left_arrived_rx) = mpsc::sync_channel(1);
        let (right_arrived_tx, right_arrived_rx) = mpsc::sync_channel(1);
        let (left, right) = tokio::join!(
            pool.submit(Duration::from_secs(10), move |_, _| {
                let _ = left_arrived_tx.send(());
                Ok::<_, atm_storage::ReadLaneError>((
                    "left",
                    right_arrived_rx
                        .recv_timeout(Duration::from_secs(5))
                        .is_ok(),
                ))
            }),
            pool.submit(Duration::from_secs(10), move |_, _| {
                let _ = right_arrived_tx.send(());
                Ok::<_, atm_storage::ReadLaneError>((
                    "right",
                    left_arrived_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
                ))
            })
        );
        let (left_name, left_observed_right) = left.expect("left query");
        let (right_name, right_observed_left) = right.expect("right query");
        assert_eq!(left_name, "left");
        assert_eq!(right_name, "right");
        assert!(
            left_observed_right && right_observed_left,
            "two worker pool must keep both independent reads in flight simultaneously"
        );
    }

    #[tokio::test]
    async fn tool_reads_are_capped_below_shared_pool_capacity() {
        let pool = Arc::new(test_pool(test_config(2, 2, Duration::from_millis(50), 2)));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let tool_task = {
            let pool = Arc::clone(&pool);
            tokio::spawn(async move {
                pool.submit_tool(HANG_GUARD, move |_, _| {
                    let _ = started_tx.send(());
                    release_rx.recv().expect("test releases tool read");
                    Ok::<_, atm_storage::ReadLaneError>(())
                })
                .await
            })
        };
        started_rx.await.expect("tool read started");
        let capped = pool
            .submit_tool(Duration::ZERO, |_, _| {
                Ok::<_, atm_storage::ReadLaneError>(())
            })
            .await
            .expect_err("second tool read must respect the sub-cap");
        assert_eq!(
            capped,
            atm_storage::ReadLaneError::DeadlineExpired {
                stage: "waiting for tool read capacity",
                budget_ms: 0,
                elapsed_ms: 0,
            }
        );
        pool.submit(HANG_GUARD, |_, _| {
            Ok::<_, atm_storage::ReadLaneError>("agent")
        })
        .await
        .expect("agent traffic may use the second shared worker");
        release_tx.send(()).expect("release tool read");
        tool_task.await.expect("tool join").expect("tool result");
    }

    #[tokio::test]
    async fn bounded_queue_expires_and_rejects_saturation_without_serializing_reads() {
        let pool = Arc::new(test_pool(test_config(1, 1, Duration::from_millis(20), 1)));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let active_pool = Arc::clone(&pool);
        let active_task = tokio::spawn(async move {
            active_pool
                .submit(HANG_GUARD, move |_, _| {
                    let _ = started_tx.send(());
                    release_rx.recv().expect("test releases active read");
                    Ok::<_, atm_storage::ReadLaneError>(())
                })
                .await
        });
        started_rx.await.expect("worker started");
        // Enqueue real search work with an already-expired absolute deadline.
        let reservation = pool.reserve_worker().expect("queue has capacity");
        let (reply, response) = tokio::sync::oneshot::channel();
        let request = Request {
            id: RequestId::next(&pool.inner.next_request),
            queued_at: Instant::now(),
            deadline: Instant::now() - Duration::from_secs(1),
            _tool_class_slot: None,
            run: Box::new(move |connection, target, disposition| {
                let result = super::execute_request(
                    connection,
                    target,
                    disposition,
                    Duration::ZERO,
                    |connection, target| {
                        crate::search_store::execute_search(
                            &atm_storage::MessageSearchQuery::default(),
                            connection,
                            target,
                        )
                        .map_err(crate::mailbox_reader::read_lane_storage_error)
                    },
                );
                let _ = reply.send(result);
            }),
        };
        pool.inner
            .metrics
            .queue_depth
            .fetch_add(1, Ordering::Relaxed);
        reservation
            .sender
            .send(WorkerMessage::Request(request))
            .await
            .expect("enqueue expired search");
        let saturated = pool
            .submit(HANG_GUARD, |_, _| Ok::<_, atm_storage::ReadLaneError>(()))
            .await
            .expect_err("full pool plus queue must fail closed");
        assert!(matches!(
            saturated,
            atm_storage::ReadLaneError::Saturated { .. }
        ));
        release_tx.send(()).expect("release active read");
        active_task
            .await
            .expect("join active")
            .expect("active request");
        let queued = response
            .await
            .expect("worker returns queued search")
            .expect_err("queued search must expire");
        assert_eq!(
            queued,
            atm_storage::ReadLaneError::DeadlineExpired {
                stage: "waiting in queue",
                budget_ms: 0,
                elapsed_ms: 0,
            }
        );
        let metrics = pool.metrics();
        assert!(metrics.expired_in_queue >= 1);
        assert!(metrics.saturated >= 1);
        assert_eq!(metrics.queue_depth, 0);
    }

    #[tokio::test]
    async fn nonresponsive_worker_is_quarantined_then_replaced_only_after_returning() {
        let pool = Arc::new(test_pool(test_config(1, 1, Duration::ZERO, 1)));
        let (lifecycle_tx, mut lifecycle_rx) =
            tokio::sync::mpsc::unbounded_channel::<WorkerLifecycleEvent>();
        *pool
            .inner
            .lifecycle_events
            .lock()
            .expect("reader lifecycle event lock") = Some(lifecycle_tx);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let reservation = pool.reserve_worker().expect("worker is ready");
        let request_id = RequestId::next(&pool.inner.next_request);
        let request = Request {
            id: request_id,
            queued_at: Instant::now(),
            deadline: Instant::now() + HANG_GUARD,
            _tool_class_slot: None,
            run: Box::new(move |_, _, disposition| {
                assert!(matches!(disposition, RequestDisposition::Execute));
                let _ = started_tx.send(());
                // Deliberately ignores SQLite's interrupt handle. The test
                // releases this worker only after observing quarantine.
                release_rx.recv().expect("test releases the active worker");
            }),
        };
        pool.inner
            .metrics
            .queue_depth
            .fetch_add(1, Ordering::Relaxed);
        reservation
            .sender
            .send(WorkerMessage::Request(request))
            .await
            .expect("worker accepts the request");
        tokio::time::timeout(HANG_GUARD, started_rx)
            .await
            .expect("worker starts before the failure guard")
            .expect("worker start signal remains connected");
        let timed_out = pool.expire_waiting_request(reservation, request_id, HANG_GUARD);
        assert_eq!(
            timed_out,
            atm_storage::ReadLaneError::DeadlineExpired {
                stage: "executing active query",
                budget_ms: HANG_GUARD.as_millis() as u64,
                elapsed_ms: HANG_GUARD.as_millis() as u64,
            }
        );
        let quarantine_event = tokio::time::timeout(HANG_GUARD, lifecycle_rx.recv())
            .await
            .expect("nonresponsive worker enters quarantine after the controlled deadline")
            .expect("reader lifecycle event channel remains open");
        assert_eq!(quarantine_event, WorkerLifecycleEvent::Quarantined);
        let quarantined = pool.metrics();
        assert_eq!(quarantined.current_quarantined_workers, 1);
        assert_eq!(quarantined.pool_size, 1, "no early replacement is allowed");
        let exhausted = pool
            .submit(HANG_GUARD, |_, _| Ok::<_, atm_storage::ReadLaneError>(()))
            .await
            .expect_err("quarantine exhaustion rejects new reads");
        assert!(matches!(
            exhausted,
            atm_storage::ReadLaneError::Saturated {
                reason: "reader quarantine budget exhausted"
            }
        ));
        release_tx
            .send(())
            .expect("active worker is waiting for the release signal");
        let replacement_event = tokio::time::timeout(HANG_GUARD, lifecycle_rx.recv())
            .await
            .expect("returned worker must retire and be replaced after its connection drops")
            .expect("reader lifecycle event channel remains open");
        assert_eq!(replacement_event, WorkerLifecycleEvent::RetiredReplaced);
        let replaced = pool.metrics();
        assert_eq!(replaced.current_quarantined_workers, 0);
        assert_eq!(replaced.retired_replaced_workers, 1);
        assert_eq!(replaced.pool_size, 1);
        assert_eq!(
            pool.submit(HANG_GUARD, |_, _| {
                Ok::<_, atm_storage::ReadLaneError>("reclaimed")
            })
            .await
            .expect("replacement serves a new request"),
            "reclaimed"
        );
        let metrics = pool.metrics();
        assert_eq!(metrics.quarantined, 1);
        assert_eq!(metrics.interrupted_while_active, 1);
        assert_eq!(metrics.quarantine_exhausted_rejections, 1);
        let pool = Arc::try_unwrap(pool).expect("completed task releases its pool owner");
        let surviving_owner = pool.clone();
        drop(pool);
        assert_eq!(surviving_owner.inner.worker_count(), 1);
    }

    #[tokio::test]
    async fn active_sqlite_statement_is_interrupted_and_worker_capacity_is_reclaimed() {
        let pool = test_pool(test_config(1, 1, Duration::from_millis(100), 1));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (interrupted_tx, interrupted_rx) = std::sync::mpsc::sync_channel(1);
        let timed_out = pool
            .submit(Duration::from_millis(500), move |connection, _| {
                let _ = started_tx.send(());
                let result = connection.query_row(
                    "WITH RECURSIVE count(value) AS (
                         VALUES(0)
                         UNION ALL
                         SELECT value + 1 FROM count WHERE value < 1000000000
                     )
                     SELECT sum(value) FROM count;",
                    [],
                    |_| Ok(()),
                );
                let interrupted = matches!(
                    &result,
                    Err(rusqlite::Error::SqliteFailure(error, _))
                        if error.code == rusqlite::ErrorCode::OperationInterrupted
                );
                let _ = interrupted_tx.send(interrupted);
                result.map_err(|error| atm_storage::ReadLaneError::Unavailable {
                    message: error.to_string(),
                })
            })
            .await
            .expect_err("active recursive statement must reach its deadline");
        assert_eq!(
            timed_out,
            atm_storage::ReadLaneError::DeadlineExpired {
                stage: "executing active query",
                budget_ms: 500,
                elapsed_ms: 500,
            }
        );
        started_rx.await.expect("statement started before deadline");
        assert!(
            interrupted_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("worker reports query termination"),
            "the worker must observe SQLite's interrupt, not merely abandon the query"
        );
        wait_for_metrics(&pool, |metrics| {
            metrics.interrupted_while_active == 1
                && metrics.in_flight == 0
                && metrics.queue_depth == 0
                && metrics.current_quarantined_workers == 0
                && metrics.pool_size == 1
        })
        .await
        .expect("reader worker reclaim signal");
        assert_eq!(
            pool.submit(Duration::from_secs(5), |connection, _| {
                connection
                    .query_row("SELECT 1;", [], |row| row.get::<_, i64>(0))
                    .map_err(|error| atm_storage::ReadLaneError::Unavailable {
                        message: error.to_string(),
                    })
            })
            .await
            .expect("interrupted worker remains reusable"),
            1
        );
        let metrics = pool.metrics();
        assert_eq!(metrics.interrupted_while_active, 1);
        assert_eq!(metrics.current_quarantined_workers, 0);
        assert_eq!(metrics.pool_size, 1);
    }

    async fn wait_for_metrics(
        pool: &ReaderPool,
        predicate: impl Fn(&super::ReaderLaneMetricsSnapshot) -> bool,
    ) -> Result<(), tokio::time::error::Elapsed> {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let metrics = pool.metrics();
                if predicate(&metrics) {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
    }
}
