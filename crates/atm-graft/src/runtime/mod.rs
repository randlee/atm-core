use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use std::sync::mpsc::TrySendError;

use atm_core::GraftConfig;
use atm_core::boundary::{
    BuiltInPostSendDispatch, DeliveryReceipt, GraftNudgeTarget, MessageReceivedHookEmitter,
    PostSendBuiltInTarget,
};
use atm_core::error::{AtmError, AtmErrorCode};
use atm_core::graft::{
    GRAFT_RECEIVER_ACCEPT_POLL_INTERVAL, GraftPostSendResponse, GraftReceiverListener,
    GraftReceiverRequest,
};
use atm_core::protocol::LocalCapability;
use atm_core::types::{AgentName, ChatId, TeamName};

use crate::nudge_sink::GraftReceiveHook;
use crate::{
    GraftObservability, GraftSessionState, HostCronNudge, HostNudge, HostNudgeInjector,
    RECEIVE_LOOP_JOIN_DEADLINE, SessionSnapshot,
};

mod lease_client;

// `GraftReceiverLeaseClient` is re-exported at `pub(crate)` (matching its own
// definition) because `crate::lib` implements it for `GraftClient` and needs
// the path `crate::runtime::GraftReceiverLeaseClient`. The other lease-client
// items are only ever named from within this module and its `tests`
// submodule, so a plain `use` (visible to `runtime` and its descendants) is
// sufficient for them.
pub(crate) use lease_client::GraftReceiverLeaseClient;
use lease_client::{LeaseRefreshBackoff, RegisteredGraftReceiver, tick_lease_refresh};

pub(crate) const RECEIVE_LOOP_READY_DEADLINE: Duration = Duration::from_secs(3);
pub(crate) const GRAFT_LEASE_CALL_DEADLINE: Duration = Duration::from_secs(1);

const HOST_NUDGE_INJECTION_DEADLINE: Duration = Duration::from_millis(250);
const GRAFT_RECEIVER_IO_DEADLINE: Duration = Duration::from_secs(3);
/// Each recovery cycle makes a small, bounded number of bind attempts before
/// yielding to the slower re-arm cadence below.
const GRAFT_RECEIVER_REBIND_MAX_ATTEMPTS: usize = 3;
/// The first rebind delay is short enough for interactive recovery; later
/// attempts increase linearly so a persistently bad socket does not spin.
const GRAFT_RECEIVER_REBIND_INITIAL_DELAY: Duration = Duration::from_millis(100);
/// Cool down after a successful rebind before polling again, preventing a
/// repeated hard accept failure from becoming a tight rebind loop.
const GRAFT_RECEIVER_REBIND_CYCLE_DELAY: Duration = Duration::from_millis(100);
/// Wait between exhausted rebind cycles. The receiver remains armed and never
/// starts a daemon; it only retries its own loopback listener publication.
const GRAFT_RECEIVER_REARM_DELAY: Duration = Duration::from_secs(1);
/// Stop a failed recovery burst after this interval, emit a distinct degraded
/// signal, then enter a slower half-open retry cycle instead of retrying
/// indefinitely without escalation.
const GRAFT_RECEIVER_RECOVERY_MAX_DURATION: Duration = Duration::from_secs(30);
/// Give a persistently unavailable endpoint time to recover before a new
/// bounded recovery burst begins after the circuit opens.
const GRAFT_RECEIVER_RECOVERY_CIRCUIT_DELAY: Duration = Duration::from_secs(5);
/// Repeated receiver failures are initially reported after this delay, then
/// exponentially backed off to retain useful diagnostics without log storms.
const GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY: Duration = Duration::from_secs(1);
/// Cap the warning backoff so a long-lived outage still leaves a periodic,
/// actionable diagnostic trail.
const GRAFT_RECEIVER_RECOVERY_WARN_MAX_DELAY: Duration = Duration::from_secs(30);
const MAX_HOST_NUDGE_HELPERS: usize = 8;

type ReceiveLoopJoinHelper = (
    Receiver<Result<(), AtmError>>,
    JoinHandle<()>,
    std::thread::ThreadId,
);

#[derive(Debug)]
struct ReceiverRecoveryCircuit {
    began_at: Instant,
    next_warning_at: Instant,
    warning_delay: Duration,
}

impl ReceiverRecoveryCircuit {
    fn new(now: Instant) -> Self {
        Self {
            began_at: now,
            next_warning_at: now + GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY,
            warning_delay: GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY,
        }
    }

    fn warning_due(&mut self, now: Instant) -> bool {
        if now < self.next_warning_at {
            return false;
        }
        self.next_warning_at = now + self.warning_delay;
        self.warning_delay = self
            .warning_delay
            .saturating_mul(2)
            .min(GRAFT_RECEIVER_RECOVERY_WARN_MAX_DELAY);
        true
    }

    fn is_exhausted(&self, now: Instant) -> bool {
        now.duration_since(self.began_at) >= GRAFT_RECEIVER_RECOVERY_MAX_DURATION
    }

    fn reset(&mut self, now: Instant) {
        *self = Self::new(now);
    }
}

#[derive(Debug)]
struct HelperThreadBudget {
    max_inflight: usize,
    inflight: Arc<AtomicUsize>,
}

impl HelperThreadBudget {
    fn new(max_inflight: usize) -> Self {
        Self {
            max_inflight,
            inflight: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn max_inflight(&self) -> usize {
        self.max_inflight
    }

    fn inflight(&self) -> usize {
        self.inflight.load(Ordering::SeqCst)
    }

    fn try_acquire(self: &Arc<Self>) -> Option<HelperThreadPermit> {
        let mut current = self.inflight();
        loop {
            if current >= self.max_inflight {
                return None;
            }
            match self.inflight.compare_exchange(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    return Some(HelperThreadPermit {
                        inflight: Arc::clone(&self.inflight),
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }
}

struct HelperThreadPermit {
    inflight: Arc<AtomicUsize>,
}

impl Drop for HelperThreadPermit {
    fn drop(&mut self) {
        self.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One-shot startup handshake between a session owner and its receive loop.
///
/// The latch deliberately does **not** retain a sender of its own:
/// [`Self::notifier`] moves the only [`SyncSender`] to the receive-loop
/// thread. A worker that fails before signaling readiness therefore drops the
/// last sender and is observed as a disconnect immediately, instead of being
/// masked by a full `timeout` wait that reports a bare, causeless timeout
/// (the shape reported as RRG-HERMES-FLEET-NUDGE-001).
pub(crate) struct ReceiverReadyLatch {
    ready_tx: Option<SyncSender<()>>,
    ready_rx: Receiver<()>,
}

impl ReceiverReadyLatch {
    pub(crate) fn new() -> Self {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        Self {
            ready_tx: Some(ready_tx),
            ready_rx,
        }
    }

    /// Hands the receive loop the latch's only readiness sender.
    ///
    /// # Panics
    ///
    /// Panics when called more than once for one latch; each latch arms
    /// exactly one receive loop.
    pub(crate) fn notifier(&mut self) -> SyncSender<()> {
        self.ready_tx
            .take()
            .expect("a graft receiver readiness latch arms exactly one receive loop")
    }

    #[cfg(test)]
    pub(crate) fn signal_listening(&self) -> Result<(), AtmError> {
        signal_ready_sender(
            self.ready_tx
                .as_ref()
                .expect("readiness notifier was already handed to a receive loop"),
        )
    }

    pub(crate) fn wait_until_listening(
        &self,
        timeout: std::time::Duration,
    ) -> Result<(), AtmError> {
        match self.ready_rx.recv_timeout(timeout) {
            Ok(()) => Ok(()),
            Err(RecvTimeoutError::Timeout) => Err(AtmError::new(
                AtmErrorCode::WaitTimeout,
                format!(
                    "graft receiver readiness was not signaled within {timeout:?}; the receive \
                     loop is still running and has not bound its loopback endpoint"
                ),
            )),
            Err(RecvTimeoutError::Disconnected) => Err(AtmError::new(
                AtmErrorCode::InternalError,
                "graft receive loop exited before signaling readiness",
            )),
        }
    }
}

fn signal_ready_sender(ready_tx: &SyncSender<()>) -> Result<(), AtmError> {
    ready_tx.try_send(()).map_err(|error| match error {
        TrySendError::Full(()) => AtmError::new(
            AtmErrorCode::InternalError,
            "graft receiver readiness was signaled more than once",
        ),
        TrySendError::Disconnected(()) => AtmError::new(
            AtmErrorCode::InternalError,
            "graft receiver readiness latch is unavailable",
        ),
    })
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum ResultWait {
    Bounded(Duration),
    #[cfg(test)]
    UntilComplete,
}

#[cfg(test)]
impl ResultWait {
    fn receive<T>(self, receiver: Receiver<T>) -> Result<T, RecvTimeoutError> {
        match self {
            Self::Bounded(deadline) => receiver.recv_timeout(deadline),
            #[cfg(test)]
            Self::UntilComplete => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
        }
    }

    fn timeout_ms(self) -> Option<u128> {
        match self {
            Self::Bounded(deadline) => Some(deadline.as_millis()),
            #[cfg(test)]
            Self::UntilComplete => None,
        }
    }

    fn duration(self) -> Option<Duration> {
        match self {
            Self::Bounded(deadline) => Some(deadline),
            #[cfg(test)]
            Self::UntilComplete => None,
        }
    }
}

struct BoundedHostNudgeInjector {
    injector: Arc<dyn HostNudgeInjector>,
    helper_budget: Arc<HelperThreadBudget>,
    #[cfg(test)]
    wait: ResultWait,
}

impl crate::HostNudgeInjector for BoundedHostNudgeInjector {
    fn inject_nudge(&self, nudge: &HostNudge) -> Result<(), AtmError> {
        let helper_permit = acquire_host_nudge_helper_permit(&self.helper_budget)?;
        let (result_tx, result_rx) = mpsc::sync_channel(1);
        spawn_host_nudge_helper(
            Arc::clone(&self.injector),
            nudge.clone(),
            helper_permit,
            result_tx,
            #[cfg(test)]
            self.wait,
        )?;
        receive_host_nudge_result(
            result_rx,
            &self.helper_budget,
            #[cfg(test)]
            self.wait,
        )
    }

    fn inject_cron_nudge(&self, nudge: &HostCronNudge) -> DeliveryReceipt {
        let Ok(helper_permit) = acquire_host_nudge_helper_permit(&self.helper_budget) else {
            return unknown_cron_receipt("graft host cron nudge helper budget is exhausted");
        };
        let (result_tx, result_rx) = mpsc::sync_channel(1);
        if spawn_host_cron_nudge_helper(
            Arc::clone(&self.injector),
            nudge.clone(),
            helper_permit,
            result_tx,
            #[cfg(test)]
            self.wait,
        )
        .is_err()
        {
            return unknown_cron_receipt("graft host cron nudge helper could not start");
        }
        receive_host_cron_nudge_result(
            result_rx,
            &self.helper_budget,
            #[cfg(test)]
            self.wait,
        )
    }
}

impl BoundedHostNudgeInjector {
    fn spawn(injector: Arc<dyn HostNudgeInjector>) -> Self {
        Self {
            injector,
            helper_budget: Arc::new(HelperThreadBudget::new(MAX_HOST_NUDGE_HELPERS)),
            #[cfg(test)]
            wait: TEST_RESULT_WAIT.with(|slot| slot.get()),
        }
    }

    #[cfg(test)]
    fn spawn_with_wait(injector: Arc<dyn HostNudgeInjector>, wait: ResultWait) -> Self {
        Self {
            injector,
            helper_budget: Arc::new(HelperThreadBudget::new(MAX_HOST_NUDGE_HELPERS)),
            wait,
        }
    }
}

fn acquire_host_nudge_helper_permit(
    helper_budget: &Arc<HelperThreadBudget>,
) -> Result<HelperThreadPermit, AtmError> {
    helper_budget.try_acquire().ok_or_else(|| {
        let error = AtmError::new(
            AtmErrorCode::WaitTimeout,
            format!(
                "graft host nudge helper budget is exhausted at {} in-flight helpers",
                helper_budget.max_inflight()
            ),
        );
        warn_host_nudge_result("helper_budget_exhausted", &error, helper_budget, None);
        error
    })
}

fn spawn_host_nudge_helper(
    injector: Arc<dyn HostNudgeInjector>,
    nudge: HostNudge,
    helper_permit: HelperThreadPermit,
    result_tx: SyncSender<Result<(), AtmError>>,
    #[cfg(test)] wait: ResultWait,
) -> Result<(), AtmError> {
    thread::Builder::new()
        .name("atm-graft-host-nudge".to_string())
        .spawn(move || {
            let _helper_permit = helper_permit;
            let result = injector.inject_nudge(&nudge);
            if result_tx.send(result).is_err() {
                #[cfg(test)]
                let timeout_ms = wait.timeout_ms().unwrap_or_default();
                #[cfg(not(test))]
                let timeout_ms = HOST_NUDGE_INJECTION_DEADLINE.as_millis();
                tracing::debug!(
                    timeout_ms,
                    "graft host nudge helper dropped its result because the bounded caller already timed out"
                );
            }
        })
        .map(|_| ())
        .map_err(|_source| {
            AtmError::new(
                AtmErrorCode::InternalError,
                "failed to spawn graft host nudge helper",
            )
        })
}

fn receive_host_nudge_result(
    result_rx: Receiver<Result<(), AtmError>>,
    helper_budget: &Arc<HelperThreadBudget>,
    #[cfg(test)] wait: ResultWait,
) -> Result<(), AtmError> {
    #[cfg(test)]
    let received = wait.receive(result_rx);
    #[cfg(not(test))]
    let received = result_rx.recv_timeout(HOST_NUDGE_INJECTION_DEADLINE);
    match received {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => {
            #[cfg(test)]
            let timeout_ms = wait.timeout_ms();
            #[cfg(not(test))]
            let timeout_ms = Some(HOST_NUDGE_INJECTION_DEADLINE.as_millis());
            #[cfg(test)]
            let error = AtmError::new(
                AtmErrorCode::WaitTimeout,
                format!(
                    "graft host nudge injection exceeded the {}ms delivery deadline",
                    timeout_ms.expect("bounded timeout")
                ),
            );
            #[cfg(not(test))]
            let error = AtmError::new(
                AtmErrorCode::WaitTimeout,
                format!(
                    "graft host nudge injection exceeded the {:?} delivery deadline",
                    HOST_NUDGE_INJECTION_DEADLINE
                ),
            );
            warn_host_nudge_result("timeout", &error, helper_budget, timeout_ms);
            Err(error)
        }
        Err(RecvTimeoutError::Disconnected) => {
            let error = AtmError::new(
                AtmErrorCode::InternalError,
                "graft host nudge helper disconnected before returning a delivery result",
            );
            warn_host_nudge_result("disconnected", &error, helper_budget, None);
            Err(error)
        }
    }
}

fn spawn_host_cron_nudge_helper(
    injector: Arc<dyn HostNudgeInjector>,
    nudge: HostCronNudge,
    helper_permit: HelperThreadPermit,
    result_tx: SyncSender<Result<DeliveryReceipt, AtmError>>,
    #[cfg(test)] wait: ResultWait,
) -> Result<(), AtmError> {
    thread::Builder::new()
        .name("atm-graft-host-cron-nudge".to_string())
        .spawn(move || {
            let _helper_permit = helper_permit;
            let result = Ok(injector.inject_cron_nudge(&nudge));
            if result_tx.send(result).is_err() {
                #[cfg(test)]
                let timeout_ms = wait.timeout_ms().unwrap_or_default();
                #[cfg(not(test))]
                let timeout_ms = HOST_NUDGE_INJECTION_DEADLINE.as_millis();
                tracing::debug!(
                    timeout_ms,
                    "graft host cron nudge helper dropped its result because the bounded caller already timed out"
                );
            }
        })
        .map(|_| ())
        .map_err(|_source| {
            AtmError::new(
                AtmErrorCode::InternalError,
                "failed to spawn graft host cron nudge helper",
            )
        })
}

fn receive_host_cron_nudge_result(
    result_rx: Receiver<Result<DeliveryReceipt, AtmError>>,
    helper_budget: &Arc<HelperThreadBudget>,
    #[cfg(test)] wait: ResultWait,
) -> DeliveryReceipt {
    #[cfg(test)]
    let received = wait.receive(result_rx);
    #[cfg(not(test))]
    let received = result_rx.recv_timeout(HOST_NUDGE_INJECTION_DEADLINE);
    match received {
        Ok(Ok(receipt)) => receipt,
        Ok(Err(_)) => unknown_cron_receipt("graft host cron nudge result is unknown"),
        Err(RecvTimeoutError::Timeout) => {
            warn_host_nudge_result(
                "cron_timeout",
                &AtmError::new(
                    AtmErrorCode::WaitTimeout,
                    "graft host cron nudge injection exceeded its delivery deadline",
                ),
                helper_budget,
                {
                    #[cfg(test)]
                    {
                        wait.timeout_ms()
                    }
                    #[cfg(not(test))]
                    {
                        Some(HOST_NUDGE_INJECTION_DEADLINE.as_millis())
                    }
                },
            );
            unknown_cron_receipt("graft host cron nudge handoff result is unknown after timeout")
        }
        Err(RecvTimeoutError::Disconnected) => {
            warn_host_nudge_result(
                "cron_disconnected",
                &AtmError::new(
                    AtmErrorCode::InternalError,
                    "graft host cron nudge helper disconnected before returning a receipt",
                ),
                helper_budget,
                None,
            );
            unknown_cron_receipt("graft host cron nudge helper disconnected before receipt")
        }
    }
}

fn unknown_cron_receipt(reason: &'static str) -> DeliveryReceipt {
    atm_core::graft::unknown_cron_lifecycle_receipt(reason)
}

fn warn_host_nudge_result(
    outcome: &'static str,
    error: &AtmError,
    helper_budget: &Arc<HelperThreadBudget>,
    timeout_ms: Option<u128>,
) {
    tracing::warn!(
        subsystem = "atm_graft.host_nudge",
        action = "inject_nudge",
        outcome,
        timeout_ms,
        helper_budget_max = helper_budget.max_inflight(),
        helper_budget_inflight = helper_budget.inflight(),
        error_code = %error.code(),
        error_message = %error.message(),
        "graft host nudge helper error"
    );
}

pub(crate) fn load_graft_config(workspace_root: &Path) -> Result<Option<GraftConfig>, AtmError> {
    let config = atm_core::load_atm_config(workspace_root)?;
    Ok(config.map(|config| config.graft))
}

// Shared snapshot access is split across the session owner, receive loop, and
// observability callbacks. Reads dominate writes and each reader clones the
// snapshot immediately, so `Arc<RwLock<_>>` keeps mutation simple without
// holding a lock across cross-boundary calls.
type SharedSessionSnapshot = Arc<RwLock<SessionSnapshot>>;

pub(crate) fn read_snapshot(snapshot: &SharedSessionSnapshot) -> Result<SessionSnapshot, AtmError> {
    snapshot
        .read()
        .map(|snapshot| snapshot.clone())
        .map_err(|_| AtmError::daemon_unavailable("graft session snapshot lock poisoned"))
}

fn write_snapshot(
    snapshot: &SharedSessionSnapshot,
    state: GraftSessionState,
) -> Result<(), AtmError> {
    let mut snapshot = snapshot
        .write()
        .map_err(|_| AtmError::daemon_unavailable("graft session snapshot lock poisoned"))?;
    snapshot.state = state;
    Ok(())
}

pub(crate) fn set_session_state(
    snapshot: &SharedSessionSnapshot,
    state: GraftSessionState,
    observability: &dyn GraftObservability,
) -> Result<(), AtmError> {
    write_snapshot(snapshot, state)?;
    observability.session_state_changed(&read_snapshot(snapshot)?);
    Ok(())
}

#[cfg(test)]
struct TestDeadlineClock {
    now: std::sync::Mutex<Duration>,
    changed: std::sync::Condvar,
    events: mpsc::Sender<(&'static str, Duration)>,
}

#[cfg(test)]
impl TestDeadlineClock {
    fn wait_for_timeout<T>(
        &self,
        action: &'static str,
        duration: Duration,
    ) -> Result<T, RecvTimeoutError> {
        let mut now = self.now.lock().expect("test clock");
        let deadline = *now + duration;
        self.events
            .send((action, deadline))
            .expect("deadline observer");
        while *now < deadline {
            now = self.changed.wait(now).expect("test clock wait");
        }
        Err(RecvTimeoutError::Timeout)
    }

    fn advance_to(&self, time: Duration) {
        let mut now = self.now.lock().expect("test clock");
        assert!(time >= *now);
        *now = time;
        self.changed.notify_all();
    }

    fn wait_for_join<T>(
        &self,
        receiver: &Receiver<T>,
        duration: Duration,
    ) -> Result<T, RecvTimeoutError> {
        let mut now = self.now.lock().expect("test clock");
        let deadline = *now + duration;
        self.events
            .send(("join", deadline))
            .expect("deadline observer");
        loop {
            match receiver.try_recv() {
                Ok(value) => return Ok(value),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(RecvTimeoutError::Disconnected);
                }
                Err(mpsc::TryRecvError::Empty) if *now >= deadline => {
                    return Err(RecvTimeoutError::Timeout);
                }
                Err(mpsc::TryRecvError::Empty) => {
                    now = self.changed.wait(now).expect("test clock wait")
                }
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static TEST_JOIN_CLOCK: std::cell::RefCell<Option<Arc<TestDeadlineClock>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn join_receive_loop_with_deadline(
    join_handle: JoinHandle<Result<(), AtmError>>,
) -> Result<(), AtmError> {
    join_receive_loop_with_wait(join_handle, ResultWait::Bounded(RECEIVE_LOOP_JOIN_DEADLINE))
}

fn join_receive_loop_with_wait(
    join_handle: JoinHandle<Result<(), AtmError>>,
    wait: ResultWait,
) -> Result<(), AtmError> {
    let (result_rx, join_helper, join_helper_thread_id) =
        spawn_receive_loop_join_helper(join_handle)?;
    match wait.receive(result_rx) {
        Ok(result) => finish_join_receive_loop(join_helper, result),
        Err(RecvTimeoutError::Timeout) => {
            Err(join_receive_loop_timeout_error(join_helper_thread_id))
        }
        Err(RecvTimeoutError::Disconnected) => handle_join_helper_disconnect(join_helper),
    }
}

fn spawn_receive_loop_join_helper(
    join_handle: JoinHandle<Result<(), AtmError>>,
) -> Result<ReceiveLoopJoinHelper, AtmError> {
    let (result_tx, result_rx) = mpsc::sync_channel(1);
    #[cfg(test)]
    let test_clock = TEST_JOIN_CLOCK.with(|clock| clock.borrow().clone());
    let join_helper = thread::Builder::new()
        .name("atm-graft-receive-loop-join".to_string())
        .spawn(move || {
            let result = join_handle
                .join()
                .unwrap_or_else(|_| Err(receive_loop_panic_error()));
            #[cfg(test)]
            let _clock_guard = test_clock
                .as_ref()
                .map(|clock| clock.now.lock().expect("test clock"));
            let _ = result_tx.send(result);
            #[cfg(test)]
            if let Some(clock) = test_clock.as_ref() {
                clock.changed.notify_all();
            }
        })
        .map_err(join_helper_spawn_error)?;
    let join_helper_thread_id = join_helper.thread().id();
    Ok((result_rx, join_helper, join_helper_thread_id))
}

fn finish_join_receive_loop(
    join_helper: JoinHandle<()>,
    result: Result<(), AtmError>,
) -> Result<(), AtmError> {
    if join_helper.join().is_err() {
        let error = join_helper_panic_error();
        warn_runtime_error("finish_join_receive_loop", None, &error);
        return Err(error);
    }
    result
}

fn handle_join_helper_disconnect(join_helper: JoinHandle<()>) -> Result<(), AtmError> {
    join_helper.join().map_or_else(
        |_| {
            let error = join_helper_panic_error();
            warn_runtime_error("handle_join_helper_disconnect", None, &error);
            Err(error)
        },
        |_| {
            let error = join_helper_disconnect_error();
            warn_runtime_error("handle_join_helper_disconnect", None, &error);
            Err(error)
        },
    )
}

fn receive_loop_panic_error() -> AtmError {
    AtmError::daemon_unavailable("graft receiver loop panicked")
}

fn join_helper_spawn_error(_source: std::io::Error) -> AtmError {
    AtmError::daemon_unavailable("failed to spawn graft receive-loop join helper")
}

fn join_helper_panic_error() -> AtmError {
    AtmError::daemon_unavailable("graft receive-loop join helper panicked")
}

fn join_helper_disconnect_error() -> AtmError {
    AtmError::daemon_unavailable("graft receive-loop join helper disconnected unexpectedly")
}

fn join_receive_loop_timeout_error(join_helper_thread_id: std::thread::ThreadId) -> AtmError {
    tracing::debug!(
        timeout_ms = RECEIVE_LOOP_JOIN_DEADLINE.as_millis(),
        thread_id = ?join_helper_thread_id,
        "graft receive-loop join timed out; helper left detached after deadline"
    );
    AtmError::daemon_unavailable(format!(
        "graft receive loop shutdown exceeded the {:?} join deadline",
        RECEIVE_LOOP_JOIN_DEADLINE
    ))
}

fn warn_runtime_error(action: &'static str, endpoint_path: Option<&Path>, error: &AtmError) {
    match endpoint_path {
        Some(endpoint_path) => tracing::warn!(
            subsystem = "atm_graft.receiver_loop",
            action,
            outcome = "error",
            endpoint = %endpoint_path.display(),
            error_code = %error.code(),
            error_message = %error.message(),
            "graft receiver runtime error"
        ),
        None => tracing::warn!(
            subsystem = "atm_graft.receiver_loop",
            action,
            outcome = "error",
            error_code = %error.code(),
            error_message = %error.message(),
            "graft receiver runtime error"
        ),
    }
}

pub(crate) struct GraftReceiverLoopContext {
    pub(crate) graft_root: PathBuf,
    pub(crate) team: TeamName,
    pub(crate) agent: AgentName,
    pub(crate) owner_chat_id: Option<ChatId>,
    pub(crate) client: Option<Arc<dyn GraftReceiverLeaseClient>>,
    pub(crate) snapshot: SharedSessionSnapshot,
    pub(crate) injector: Arc<dyn HostNudgeInjector>,
    pub(crate) lease_wait: ResultWait,
    pub(crate) observability: Arc<dyn GraftObservability>,
    pub(crate) stop_rx: Receiver<()>,
    pub(crate) ready_tx: Option<SyncSender<()>>,
    pub(crate) receiver_target_tx: Option<SyncSender<(SocketAddr, LocalCapability)>>,
}

pub(crate) fn run_graft_receiver_loop(ctx: GraftReceiverLoopContext) -> Result<(), AtmError> {
    run_graft_receiver_loop_with_clock(
        ctx,
        ResultWait::Bounded(HOST_NUDGE_INJECTION_DEADLINE),
        Instant::now,
    )
}

#[cfg(test)]
fn run_graft_receiver_loop_with_wait(
    ctx: GraftReceiverLoopContext,
    wait: ResultWait,
) -> Result<(), AtmError> {
    run_graft_receiver_loop_with_clock(ctx, wait, Instant::now)
}

#[cfg(test)]
fn run_graft_receiver_loop_with_wait_and_clock(
    ctx: GraftReceiverLoopContext,
    wait: ResultWait,
    now: impl Fn() -> Instant,
) -> Result<(), AtmError> {
    run_graft_receiver_loop_with_clock(ctx, wait, now)
}

fn run_graft_receiver_loop_with_clock(
    ctx: GraftReceiverLoopContext,
    injector_wait: ResultWait,
    now: impl Fn() -> Instant,
) -> Result<(), AtmError> {
    let injector = BoundedHostNudgeInjector::spawn(Arc::clone(&ctx.injector), injector_wait);
    let result = listen_for_graft_nudges(&ctx, &injector, &now);
    let terminal_state = if result.is_ok() {
        GraftSessionState::Closed
    } else {
        GraftSessionState::Degraded
    };
    if let Err(state_error) =
        set_session_state(&ctx.snapshot, terminal_state, ctx.observability.as_ref())
    {
        if result.is_ok() {
            return Err(state_error);
        }
        warn_runtime_error("set_session_state", Some(&ctx.graft_root), &state_error);
    }
    result
}

#[cfg(test)]
thread_local! {
    static TEST_RESULT_WAIT: std::cell::Cell<ResultWait> = const { std::cell::Cell::new(ResultWait::Bounded(HOST_NUDGE_INJECTION_DEADLINE)) };
    static TEST_LEASE_CLOCK: std::cell::RefCell<Option<Box<dyn Fn() -> Instant>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn test_lease_now() -> Instant {
    TEST_LEASE_CLOCK.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or_else(Instant::now, |clock| clock())
    })
}

#[cfg(test)]
fn run_graft_receiver_loop_with_wait(
    ctx: GraftReceiverLoopContext,
    wait: ResultWait,
) -> Result<(), AtmError> {
    run_graft_receiver_loop_with_clock(ctx, wait, Instant::now)
}

#[cfg(test)]
fn run_graft_receiver_loop_with_clock(
    ctx: GraftReceiverLoopContext,
    wait: ResultWait,
    now: impl Fn() -> Instant + 'static,
) -> Result<(), AtmError> {
    TEST_RESULT_WAIT.with(|slot| slot.set(wait));
    TEST_LEASE_CLOCK.with(|slot| *slot.borrow_mut() = Some(Box::new(now)));
    let result = run_graft_receiver_loop(ctx);
    TEST_LEASE_CLOCK.with(|slot| *slot.borrow_mut() = None);
    TEST_RESULT_WAIT.with(|slot| slot.set(ResultWait::Bounded(HOST_NUDGE_INJECTION_DEADLINE)));
    result
}

fn listen_for_graft_nudges(
    ctx: &GraftReceiverLoopContext,
    injector: &BoundedHostNudgeInjector,
) -> Result<(), AtmError> {
    let listener = activate_graft_receiver(ctx)?;
    publish_receiver_target(ctx, &listener.listener);
    if let Some(ready_tx) = ctx.ready_tx.as_ref() {
        signal_ready_sender(ready_tx)?;
    }
    serve_registered_receiver(ctx, injector, listener)
}

fn serve_registered_receiver(
    ctx: &GraftReceiverLoopContext,
    injector: &BoundedHostNudgeInjector,
    mut listener: RegisteredGraftReceiver,
) -> Result<(), AtmError> {
    // Non-blocking accept + poll: the loop re-checks its stop signal every
    // ACCEPT_POLL_INTERVAL instead of parking in a blocking accept, so no
    // wake-by-connect machinery is needed to unblock shutdown.
    #[cfg(test)]
    let mut lease_backoff = LeaseRefreshBackoff::new(test_lease_now());
    #[cfg(not(test))]
    let mut lease_backoff = LeaseRefreshBackoff::new(Instant::now());
    loop {
        if stop_requested(&ctx.stop_rx) {
            return Ok(());
        }
        tick_lease_refresh(ctx, &mut listener, &mut lease_backoff);
        #[cfg(test)]
        let accepted = if TEST_FORCED_EMPTY_POLLS.with(|slot| {
            slot.borrow().as_ref().is_some_and(|remaining| {
                remaining
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                        count.checked_sub(1)
                    })
                    .is_ok()
            })
        }) {
            Ok(None)
        } else {
            listener.listener.poll_accept()
        };
        #[cfg(not(test))]
        let accepted = listener.listener.poll_accept();
        match accepted {
            Ok(Some(mut stream)) => {
                #[cfg(test)]
                test_receiver_failure()?;
                if stop_requested(&ctx.stop_rx) {
                    return Ok(());
                }
                if let Err(error) =
                    handle_graft_receiver_connection(ctx, injector, &listener.listener, &mut stream)
                {
                    warn_runtime_error(
                        "handle_graft_receiver_connection",
                        Some(&ctx.graft_root),
                        &error,
                    );
                }
            }
            Ok(None) => {
                #[cfg(test)]
                TEST_POLL_EVENTS.with(|slot| {
                    if let Some(events) = slot.borrow().as_ref() {
                        let _ = events.send(TestWakeEvent::EmptyPoll);
                    }
                });
                #[cfg(test)]
                let stop = TEST_LEASE_WAKE.with(|slot| {
                    if let Some(wake) = slot.borrow().as_ref() {
                        wake.recv().expect("test wakes receiver");
                        stop_requested(&ctx.stop_rx)
                    } else {
                        wait_for_stop_or_delay(&ctx.stop_rx, GRAFT_RECEIVER_ACCEPT_POLL_INTERVAL)
                    }
                });
                #[cfg(not(test))]
                let stop =
                    wait_for_stop_or_delay(&ctx.stop_rx, GRAFT_RECEIVER_ACCEPT_POLL_INTERVAL);
                if stop {
                    return Ok(());
                }
            }
            Err(error) => match recover_after_poll_accept_error(ctx, listener, &error)? {
                Some(rebound_listener) => listener = rebound_listener,
                None => return Ok(()),
            },
        }
    }
}

#[cfg(test)]
fn receiver_loop_iteration(
    ctx: &GraftReceiverLoopContext,
    injector: &BoundedHostNudgeInjector,
    mut listener: RegisteredGraftReceiver,
    lease_backoff: &mut LeaseRefreshBackoff,
    now: &impl Fn() -> Instant,
) -> Result<Option<RegisteredGraftReceiver>, AtmError> {
    if stop_requested(&ctx.stop_rx) {
        return Ok(None);
    }
    tick_lease_refresh(ctx, &mut listener, lease_backoff, now);
    match listener.listener.poll_accept() {
        Ok(Some(mut stream)) => {
            if stop_requested(&ctx.stop_rx) {
                return Ok(None);
            }
            if let Err(error) =
                handle_graft_receiver_connection(ctx, injector, &listener.listener, &mut stream)
            {
                warn_runtime_error(
                    "handle_graft_receiver_connection",
                    Some(&ctx.graft_root),
                    &error,
                );
            }
            Ok(Some(listener))
        }
        Ok(None) => Ok(Some(listener)),
        Err(error) => recover_after_poll_accept_error(ctx, listener, &error),
    }
}

fn publish_receiver_target(ctx: &GraftReceiverLoopContext, listener: &GraftReceiverListener) {
    if let Some(target_tx) = &ctx.receiver_target_tx
        && let Ok(endpoint) = listener.local_addr()
    {
        let _ = target_tx.send((endpoint, listener.capability().clone()));
    }
}

fn activate_graft_receiver(
    ctx: &GraftReceiverLoopContext,
) -> Result<RegisteredGraftReceiver, AtmError> {
    match GraftReceiverListener::bind(
        &ctx.graft_root,
        &ctx.team,
        &ctx.agent,
        ctx.owner_chat_id.clone(),
    ) {
        Ok(listener) => {
            let mut receiver = RegisteredGraftReceiver::new(listener, ctx);
            if let Err(error) = receiver.announce() {
                warn_runtime_error("register_graft_receiver", Some(&ctx.graft_root), &error);
            }
            let snapshot = read_snapshot(&ctx.snapshot)?;
            ctx.observability
                .receiver_ownership(&snapshot, "activate_receiver_owner", "ok");
            Ok(receiver)
        }
        Err(error) => {
            let snapshot = read_snapshot(&ctx.snapshot)?;
            let outcome = if error.code() == AtmErrorCode::GraftReceiverAlreadyActive {
                "conflict"
            } else {
                "error"
            };
            ctx.observability
                .receiver_ownership(&snapshot, "activate_receiver_owner", outcome);
            Err(error)
        }
    }
}

fn recover_after_poll_accept_error(
    ctx: &GraftReceiverLoopContext,
    listener: RegisteredGraftReceiver,
    error: &AtmError,
) -> Result<Option<RegisteredGraftReceiver>, AtmError> {
    warn_runtime_error("poll_graft_receiver", Some(&ctx.graft_root), error);
    drop(listener);
    recover_graft_receiver(ctx)
}

#[cfg(test)]
type TestRebind =
    Box<dyn FnMut(&GraftReceiverLoopContext) -> Result<Option<RegisteredGraftReceiver>, AtmError>>;
#[cfg(test)]
thread_local! {
    static TEST_REBIND: std::cell::RefCell<Option<TestRebind>> = const { std::cell::RefCell::new(None) };
}

fn recover_graft_receiver(
    ctx: &GraftReceiverLoopContext,
) -> Result<Option<RegisteredGraftReceiver>, AtmError> {
    set_session_state(
        &ctx.snapshot,
        GraftSessionState::Degraded,
        ctx.observability.as_ref(),
    )?;
    let mut recovery_circuit = ReceiverRecoveryCircuit::new(Instant::now());
    loop {
        if stop_requested(&ctx.stop_rx) {
            return Ok(None);
        }
        #[cfg(test)]
        let rebound = TEST_REBIND.with(|slot| match slot.borrow_mut().as_mut() {
            Some(rebind) => rebind(ctx),
            None => rebind_graft_receiver(ctx),
        });
        #[cfg(not(test))]
        let rebound = rebind_graft_receiver(ctx);
        match rebound {
            Ok(Some(listener)) => {
                set_session_state(
                    &ctx.snapshot,
                    GraftSessionState::Listening,
                    ctx.observability.as_ref(),
                )?;
                if wait_for_stop_or_delay(&ctx.stop_rx, GRAFT_RECEIVER_REBIND_CYCLE_DELAY) {
                    return Ok(None);
                }
                return Ok(Some(listener));
            }
            Ok(None) => return Ok(None),
            Err(error) => {
                let now = Instant::now();
                let snapshot = read_snapshot(&ctx.snapshot)?;
                if recovery_circuit.warning_due(now) {
                    warn_runtime_error("rearm_graft_receiver", Some(&ctx.graft_root), &error);
                }
                if recovery_circuit.is_exhausted(now) {
                    ctx.observability.receiver_ownership(
                        &snapshot,
                        "rebind_receiver_owner",
                        "circuit_open",
                    );
                    ctx.observability.session_error(
                        &snapshot,
                        "graft_receiver_recovery_circuit_open",
                        &error,
                    );
                    warn_runtime_error(
                        "graft_receiver_recovery_circuit_open",
                        Some(&ctx.graft_root),
                        &error,
                    );
                    if wait_for_stop_or_delay(&ctx.stop_rx, GRAFT_RECEIVER_RECOVERY_CIRCUIT_DELAY) {
                        return Ok(None);
                    }
                    recovery_circuit.reset(Instant::now());
                } else {
                    ctx.observability.receiver_ownership(
                        &snapshot,
                        "rebind_receiver_owner",
                        "retry",
                    );
                    if wait_for_stop_or_delay(&ctx.stop_rx, GRAFT_RECEIVER_REARM_DELAY) {
                        return Ok(None);
                    }
                }
            }
        }
    }
}

fn rebind_graft_receiver(
    ctx: &GraftReceiverLoopContext,
) -> Result<Option<RegisteredGraftReceiver>, AtmError> {
    let mut last_error = None;
    for attempt in 1..=GRAFT_RECEIVER_REBIND_MAX_ATTEMPTS {
        match GraftReceiverListener::bind(
            &ctx.graft_root,
            &ctx.team,
            &ctx.agent,
            ctx.owner_chat_id.clone(),
        ) {
            Ok(listener) => {
                let mut receiver = RegisteredGraftReceiver::new(listener, ctx);
                publish_receiver_target(ctx, &receiver.listener);
                if let Err(error) = receiver.announce() {
                    warn_runtime_error("register_graft_receiver", Some(&ctx.graft_root), &error);
                }
                let snapshot = read_snapshot(&ctx.snapshot)?;
                ctx.observability
                    .receiver_ownership(&snapshot, "rebind_receiver_owner", "ok");
                return Ok(Some(receiver));
            }
            Err(error) => {
                last_error = Some(error);
                if attempt < GRAFT_RECEIVER_REBIND_MAX_ATTEMPTS {
                    let delay = GRAFT_RECEIVER_REBIND_INITIAL_DELAY.saturating_mul(attempt as u32);
                    if wait_for_stop_or_delay(&ctx.stop_rx, delay) {
                        return Ok(None);
                    }
                }
            }
        }
    }
    let snapshot = read_snapshot(&ctx.snapshot)?;
    ctx.observability
        .receiver_ownership(&snapshot, "rebind_receiver_owner", "error");
    Err(last_error.expect("at least one graft receiver rebind attempt"))
}

fn wait_for_stop_or_delay(stop_rx: &Receiver<()>, delay: Duration) -> bool {
    matches!(
        stop_rx.recv_timeout(delay),
        Ok(()) | Err(RecvTimeoutError::Disconnected)
    )
}

fn stop_requested(stop_rx: &Receiver<()>) -> bool {
    matches!(
        stop_rx.try_recv(),
        Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected)
    )
}

fn handle_graft_receiver_connection(
    ctx: &GraftReceiverLoopContext,
    injector: &BoundedHostNudgeInjector,
    listener: &GraftReceiverListener,
    stream: &mut TcpStream,
) -> Result<(), AtmError> {
    match listener.read_receiver_request(stream, GRAFT_RECEIVER_IO_DEADLINE)? {
        GraftReceiverRequest::PostSend(request) => {
            let event = request.event;
            let dispatch = BuiltInPostSendDispatch {
                target: PostSendBuiltInTarget::Graft(GraftNudgeTarget {
                    recipient: event.recipient.clone(),
                    recipient_team: event.recipient_team.clone(),
                    rendered_nudge: request.rendered_nudge,
                }),
                event,
                kind: request.kind,
            };
            let response =
                match GraftReceiveHook::new(injector, &ctx.snapshot, ctx.observability.as_ref())
                    .emit_received_message(
                        &dispatch,
                        atm_core::RequestDeadline::after(GRAFT_RECEIVER_IO_DEADLINE),
                    ) {
                    Ok(_) => GraftPostSendResponse::Delivered,
                    Err(error) => GraftPostSendResponse::Error(error),
                };
            listener.write_response(stream, &response)
        }
        GraftReceiverRequest::CronLifecycle(request) => {
            let receipt =
                GraftReceiveHook::new(injector, &ctx.snapshot, ctx.observability.as_ref())
                    .deliver_cron_lifecycle(request);
            listener.write_cron_lifecycle_receipt(stream, &receipt)
        }
    }
}

#[cfg(test)]
mod tests {
    use atm_core::boundary::{NudgeKind, PostSendHookEvent};
    use atm_core::error::{AtmError, AtmErrorCode};
    use atm_core::graft::{
        GraftPostSendRequest, GraftPostSendResponse, GraftPostSendWireRequest,
        GraftReceiverListener, read_graft_post_send_message, write_graft_post_send_message,
    };
    use atm_core::protocol::{
        CLI_SCHEMA_VERSION, CompatibilityVerdict, HttpApiVersion, LocalCapability, OwnerGeneration,
        ReleaseVersion, RequestEnvelope, ResponseEnvelope,
    };
    use atm_core::schema::AtmMessageId;
    use atm_core::test_support::{TEST_LEAD, TEST_QA, TEST_TEAM};
    use atm_core::transport::testing::FakeClientTransport;
    use atm_core::types::{AgentName, ChatId, TeamName};
    use std::collections::HashMap;
    use std::fs;
    use std::io::Write;
    use std::net::{SocketAddr, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Barrier, Mutex, RwLock};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    use crate::{GraftClient, GraftObservability, HostNudge, HostNudgeInjector};

    use super::{
        BoundedHostNudgeInjector, GRAFT_LEASE_CALL_DEADLINE, GRAFT_RECEIVER_RECOVERY_MAX_DURATION,
        GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY, GraftReceiverLeaseClient,
        GraftReceiverLoopContext, HelperThreadBudget, MAX_HOST_NUDGE_HELPERS,
        RECEIVE_LOOP_READY_DEADLINE, ReceiverReadyLatch, ReceiverRecoveryCircuit,
        RegisteredGraftReceiver, ResultWait, handle_graft_receiver_connection,
        join_receive_loop_with_deadline, join_receive_loop_with_wait, load_graft_config,
        read_snapshot, recover_after_poll_accept_error, recover_graft_receiver_with,
        wait_for_stop_or_delay,
    };
    use crate::{GraftSessionState, SessionSnapshot};

    fn compatible_response() -> ResponseEnvelope {
        ResponseEnvelope::CompatibilityVerdict(CompatibilityVerdict::Compatible {
            daemon_release: ReleaseVersion::current(),
            daemon_schema_version: CLI_SCHEMA_VERSION,
            daemon_http_api_version: HttpApiVersion::current(),
        })
    }

    #[derive(Debug, Default)]
    struct RecordingInjector {
        nudges: Mutex<Vec<HostNudge>>,
    }

    impl HostNudgeInjector for RecordingInjector {
        fn inject_nudge(&self, nudge: &HostNudge) -> Result<(), AtmError> {
            self.nudges.lock().expect("nudges lock").push(nudge.clone());
            Ok(())
        }
    }

    struct StopAfterNInjector {
        calls: Arc<AtomicUsize>,
        stop_after: usize,
        stop_tx: mpsc::Sender<()>,
    }

    impl HostNudgeInjector for StopAfterNInjector {
        fn inject_nudge(&self, nudge: &HostNudge) -> Result<(), AtmError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == self.stop_after {
                self.stop_tx.send(()).expect("signal stop after N");
            }
            assert!(
                call <= self.stop_after,
                "injector called after stop threshold"
            );
            assert_eq!(nudge.body, "review failing smoke lane");
            Ok(())
        }
    }

    #[derive(Debug)]
    struct FailingInjector;

    impl HostNudgeInjector for FailingInjector {
        fn inject_nudge(&self, _nudge: &HostNudge) -> Result<(), AtmError> {
            Err(AtmError::for_code(AtmErrorCode::PostSendGraftUnavailable))
        }
    }

    #[derive(Debug, Default)]
    struct NoopObservability;

    impl GraftObservability for NoopObservability {}

    struct SessionStateSignal {
        closed: mpsc::SyncSender<()>,
    }

    impl GraftObservability for SessionStateSignal {
        fn session_state_changed(&self, snapshot: &SessionSnapshot) {
            if snapshot.state == GraftSessionState::Closed {
                self.closed.send(()).expect("signal closed state");
            }
        }
    }

    #[derive(Debug)]
    struct FirstCallBlocksInjector {
        first_call_gate: Mutex<Option<mpsc::Receiver<()>>>,
        first_started: mpsc::Sender<()>,
        call_count: AtomicUsize,
    }

    impl HostNudgeInjector for FirstCallBlocksInjector {
        fn inject_nudge(&self, _nudge: &HostNudge) -> Result<(), AtmError> {
            let call_index = self.call_count.fetch_add(1, Ordering::SeqCst);
            if call_index == 0 {
                self.first_started
                    .send(())
                    .expect("signal first helper started");
                let gate = self
                    .first_call_gate
                    .lock()
                    .expect("first_call_gate lock")
                    .take()
                    .expect("first call gate");
                gate.recv().expect("release first call");
            }
            Ok(())
        }
    }

    #[derive(Debug)]
    struct AlwaysBlocksInjector {
        release: Mutex<mpsc::Receiver<()>>,
        started: mpsc::Sender<Result<(), String>>,
        entered: Arc<AtomicBool>,
        call_count: AtomicUsize,
    }

    impl HostNudgeInjector for AlwaysBlocksInjector {
        fn inject_nudge(&self, _nudge: &HostNudge) -> Result<(), AtmError> {
            self.call_count.fetch_add(1, Ordering::SeqCst);
            self.entered.store(true, Ordering::SeqCst);
            self.started.send(Ok(())).expect("signal helper started");
            self.release
                .lock()
                .expect("release lock")
                .recv()
                .expect("release helper");
            Ok(())
        }
    }

    struct DeliveryEntryGuard {
        entered: Arc<AtomicBool>,
        started: mpsc::Sender<Result<(), String>>,
    }

    impl Drop for DeliveryEntryGuard {
        fn drop(&mut self) {
            if !self.entered.load(Ordering::SeqCst) {
                let _ = self
                    .started
                    .send(Err("delivery exited before injector entry".to_owned()));
            }
        }
    }

    fn spawn_observed_delivery<T: Send + 'static>(
        entered: Arc<AtomicBool>,
        started: mpsc::Sender<Result<(), String>>,
        deliver: impl FnOnce() -> T + Send + 'static,
    ) -> std::thread::JoinHandle<T> {
        std::thread::spawn(move || {
            let _entry_guard = DeliveryEntryGuard { entered, started };
            deliver()
        })
    }

    struct TestPaths {
        _tempdir: TempDir,
        workspace_root: PathBuf,
    }

    type SpawnedReceiver = (
        std::sync::mpsc::Sender<()>,
        std::thread::JoinHandle<Result<(), AtmError>>,
        Arc<RwLock<SessionSnapshot>>,
        (SocketAddr, LocalCapability),
    );

    #[derive(Clone)]
    struct TestWake {
        wake: mpsc::Sender<()>,
        events_tx: mpsc::Sender<super::TestWakeEvent>,
        events_rx: Arc<Mutex<mpsc::Receiver<super::TestWakeEvent>>>,
        state: Arc<Mutex<TestWakeState>>,
    }

    #[derive(Default)]
    struct TestWakeState {
        receiver_exit: Option<String>,
        active_stream: Option<TcpStream>,
        exit_watchers: Vec<mpsc::Sender<Result<(), String>>>,
    }

    impl TestWake {
        fn send(&self, value: ()) -> Result<(), mpsc::SendError<()>> {
            self.wake.send(value)
        }

        fn receiver_exited(&self, reason: String) {
            let mut state = self.state.lock().expect("test wake state");
            if let Some(stream) = state.active_stream.take() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            state.receiver_exit = Some(reason.clone());
            for watcher in state.exit_watchers.drain(..) {
                let _ = watcher.send(Err(reason.clone()));
            }
            let _ = self
                .events_tx
                .send(super::TestWakeEvent::ReceiverExited(reason));
        }

        fn watch_exit(&self, watcher: mpsc::Sender<Result<(), String>>) {
            let mut state = self.state.lock().expect("test wake state");
            if let Some(reason) = &state.receiver_exit {
                let _ = watcher.send(Err(reason.clone()));
            } else {
                state.exit_watchers.push(watcher);
            }
        }
    }

    fn test_wake() -> (TestWake, mpsc::Receiver<()>) {
        let (wake, wake_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        (
            TestWake {
                wake,
                events_tx,
                events_rx: Arc::new(Mutex::new(events_rx)),
                state: Arc::new(Mutex::new(TestWakeState::default())),
            },
            wake_rx,
        )
    }

    struct ActiveTestDelivery(TestWake);

    impl Drop for ActiveTestDelivery {
        fn drop(&mut self) {
            if let Some(stream) = self
                .0
                .state
                .lock()
                .expect("test wake state")
                .active_stream
                .take()
            {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    struct TestReceiverExit {
        wake: TestWake,
        reason: String,
    }

    impl Drop for TestReceiverExit {
        fn drop(&mut self) {
            self.wake.receiver_exited(self.reason.clone());
        }
    }

    fn run_test_receiver(
        wake: TestWake,
        run: impl FnOnce() -> Result<(), AtmError>,
    ) -> Result<(), AtmError> {
        let mut exit = TestReceiverExit {
            wake,
            reason: "receiver panicked".to_owned(),
        };
        let result = run();
        exit.reason = match &result {
            Ok(()) => "receiver exited".to_owned(),
            Err(error) => format!("receiver failed: {error}"),
        };
        result
    }

    type WakeSpawnedReceiver = (
        mpsc::Sender<()>,
        std::thread::JoinHandle<Result<(), AtmError>>,
        Arc<RwLock<SessionSnapshot>>,
        (SocketAddr, LocalCapability),
        TestWake,
    );

    fn test_paths() -> TestPaths {
        let tempdir = TempDir::new().expect("tempdir");
        let workspace_root = tempdir.path().join("workspace");
        fs::create_dir_all(&workspace_root).expect("create workspace dir");
        TestPaths {
            _tempdir: tempdir,
            workspace_root,
        }
    }

    fn legacy_endpoint_path(paths: &TestPaths) -> PathBuf {
        paths
            .workspace_root
            .join(".atm")
            .join("graft")
            .join(TEST_TEAM)
            .join(format!("{TEST_QA}.json"))
    }

    fn bind_receiver(
        paths: &TestPaths,
        owner_chat_id: Option<ChatId>,
    ) -> Result<GraftReceiverListener, AtmError> {
        GraftReceiverListener::bind(
            &paths.workspace_root,
            &TeamName::from_validated(TEST_TEAM),
            &AgentName::from_validated(TEST_QA),
            owner_chat_id,
        )
    }

    fn deliver_request_with_wake(
        endpoint: SocketAddr,
        capability: &LocalCapability,
        event: PostSendHookEvent,
        wake: &TestWake,
    ) -> GraftPostSendResponse {
        try_deliver_request_with_wake(endpoint, capability, event, wake).expect("deliver request")
    }

    fn try_deliver_request_with_wake(
        endpoint: SocketAddr,
        capability: &LocalCapability,
        event: PostSendHookEvent,
        wake: &TestWake,
    ) -> Result<GraftPostSendResponse, AtmError> {
        let mut stream = TcpStream::connect(endpoint)
            .map_err(|error| AtmError::daemon_unavailable("connect receiver").with_cause(error))?;
        {
            let mut state = wake.state.lock().expect("test wake state");
            if let Some(reason) = &state.receiver_exit {
                return Err(AtmError::daemon_unavailable(reason.clone()));
            }
            state.active_stream = Some(stream.try_clone().map_err(|error| {
                AtmError::daemon_unavailable("clone delivery socket").with_cause(error)
            })?);
        }
        let _active = ActiveTestDelivery(wake.clone());
        let request = GraftPostSendWireRequest {
            capability_base64url: capability.to_base64url(),
            request: GraftPostSendRequest {
                event,
                kind: NudgeKind::Steer,
                rendered_nudge: "<atm>test nudge</atm>".to_owned(),
            },
        };
        write_graft_post_send_message(&mut stream, &request, "write request", "oversize request")?;
        stream
            .flush()
            .map_err(|error| AtmError::daemon_unavailable("flush request").with_cause(error))?;
        let events = wake.events_rx.lock().expect("one delivery at a time");
        let response_events = wake.events_tx.clone();
        let reader = std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                read_graft_post_send_message(&mut stream, "read response", "oversize response")
            }))
            .unwrap_or_else(|_| {
                Err(AtmError::daemon_unavailable(
                    "test response reader panicked",
                ))
            });
            let _ = response_events.send(super::TestWakeEvent::Response(result));
        });
        let _ = wake.send(());
        let response = loop {
            match events.recv().expect("receiver event") {
                super::TestWakeEvent::EmptyPoll => {
                    let _ = wake.send(());
                }
                super::TestWakeEvent::Response(result) => break result,
                super::TestWakeEvent::ReceiverExited(reason) => {
                    break Err(AtmError::daemon_unavailable(reason));
                }
            }
        };
        reader.join().expect("response reader thread");
        wake.state.lock().expect("test wake state").active_stream = None;
        response
    }

    fn request_event() -> PostSendHookEvent {
        PostSendHookEvent {
            sender: AgentName::from_validated(TEST_LEAD),
            sender_chat_id: None,
            sender_team: TeamName::from_validated(TEST_TEAM),
            sender_host: None,
            recipient: AgentName::from_validated(TEST_QA),
            recipient_team: TeamName::from_validated(TEST_TEAM),
            message_id: AtmMessageId::new(),
            description: "review failing smoke lane".to_string(),
            requires_ack: false,
            is_ack: false,
            task_id: None,
            task_transition: None,
            recipient_pane_id: None,
        }
    }

    fn request_nudge() -> HostNudge {
        let event = request_event();
        HostNudge {
            kind: NudgeKind::Steer,
            body: event.description.clone(),
            notice_text: format!("📬 from {}\n{}", event.source_address(), event.description),
            event,
        }
    }

    fn spawn_receiver(
        graft_root: PathBuf,
        injector: Arc<dyn HostNudgeInjector>,
    ) -> WakeSpawnedReceiver {
        spawn_receiver_with_client(graft_root, injector, None)
    }

    fn spawn_receiver_with_client(
        graft_root: PathBuf,
        injector: Arc<dyn HostNudgeInjector>,
        client: Option<GraftClient>,
    ) -> WakeSpawnedReceiver {
        spawn_receiver_with_forced_empty(graft_root, injector, client, None, false)
    }

    fn spawn_receiver_with_forced_empty(
        graft_root: PathBuf,
        injector: Arc<dyn HostNudgeInjector>,
        client: Option<GraftClient>,
        forced_empty: Option<Arc<AtomicUsize>>,
        fail_before_response: bool,
    ) -> WakeSpawnedReceiver {
        let (stop_tx, stop_rx) = mpsc::channel();
        let (wake, wake_rx) = test_wake();
        let poll_events = wake.events_tx.clone();
        let exit_wake = wake.clone();
        let mut ready_latch = ReceiverReadyLatch::new();
        let (target_tx, target_rx) = mpsc::sync_channel(1);
        let snapshot = Arc::new(RwLock::new(SessionSnapshot {
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            state: GraftSessionState::Listening,
        }));
        let ctx = GraftReceiverLoopContext {
            graft_root,
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            owner_chat_id: None,
            client: client.map(|client| Arc::new(client) as Arc<dyn GraftReceiverLeaseClient>),
            snapshot: Arc::clone(&snapshot),
            injector,
            lease_wait: ResultWait::Bounded(GRAFT_LEASE_CALL_DEADLINE),
            observability: Arc::new(NoopObservability),
            stop_rx,
            ready_tx: Some(ready_latch.notifier()),
            receiver_target_tx: Some(target_tx),
        };
        let join = std::thread::spawn(move || {
            super::TEST_LEASE_WAKE.with(|slot| *slot.borrow_mut() = Some(wake_rx));
            super::TEST_POLL_EVENTS.with(|slot| *slot.borrow_mut() = Some(poll_events));
            super::TEST_FORCED_EMPTY_POLLS.with(|slot| *slot.borrow_mut() = forced_empty);
            super::TEST_FAIL_BEFORE_RESPONSE.with(|flag| flag.set(fail_before_response));
            run_test_receiver(exit_wake, || {
                super::run_graft_receiver_loop_with_wait(ctx, ResultWait::UntilComplete)
            })
        });
        ready_latch.ready_rx.recv().expect("receiver ready");
        let target = target_rx.recv().expect("receiver target");
        (stop_tx, join, snapshot, target, wake)
    }

    struct LeaseTickObserver {
        events: mpsc::Sender<(&'static str, GraftSessionState)>,
    }

    impl GraftObservability for LeaseTickObserver {
        fn receiver_ownership(
            &self,
            snapshot: &SessionSnapshot,
            action: &'static str,
            outcome: &'static str,
        ) {
            if action == "refresh_receiver_lease" {
                let _ = self.events.send((outcome, snapshot.state));
            }
        }
    }

    struct DrivenReceiver {
        client_streams: Vec<TcpStream>,
        snapshot: Arc<RwLock<SessionSnapshot>>,
        injector_calls: Arc<AtomicUsize>,
        lease_events: mpsc::Receiver<(&'static str, GraftSessionState)>,
    }

    impl DrivenReceiver {
        fn assert_all_delivered(&mut self) {
            for client in &mut self.client_streams {
                assert_eq!(
                    read_graft_post_send_message::<GraftPostSendResponse>(
                        client,
                        "read driven receiver response",
                        "driven receiver response too large",
                    )
                    .expect("delivery response"),
                    GraftPostSendResponse::Delivered
                );
            }
        }

        fn expect_lease_event(&self, expected: &'static str, expected_state: GraftSessionState) {
            assert_eq!(
                self.lease_events.recv().expect("lease event"),
                (expected, expected_state)
            );
        }
    }

    async fn drive_receiver_on_test_thread(
        graft_root: PathBuf,
        client: GraftClient,
        stop_after: usize,
        mut before_step: impl FnMut(usize),
    ) -> DrivenReceiver {
        assert!(stop_after > 0, "the receiver needs a stop-after-N nudge");
        let (stop_tx, stop_rx) = mpsc::channel();
        let (lease_events_tx, lease_events) = mpsc::channel();
        let injector_calls = Arc::new(AtomicUsize::new(0));
        let injector = Arc::new(StopAfterNInjector {
            calls: Arc::clone(&injector_calls),
            stop_after,
            stop_tx,
        });
        let snapshot = Arc::new(RwLock::new(SessionSnapshot {
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            state: GraftSessionState::Listening,
        }));
        let ctx = GraftReceiverLoopContext {
            graft_root,
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            owner_chat_id: None,
            client: Some(Arc::new(client)),
            snapshot: Arc::clone(&snapshot),
            injector: injector.clone(),
            lease_wait: ResultWait::UntilComplete,
            observability: Arc::new(LeaseTickObserver {
                events: lease_events_tx,
            }),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: None,
        };
        let listener = GraftReceiverListener::bind(&ctx.graft_root, &ctx.team, &ctx.agent, None)
            .expect("bind test receiver");
        let endpoint = listener.local_addr().expect("receiver endpoint");
        let capability = listener.capability().clone();
        let mut client_streams = Vec::with_capacity(stop_after);
        for _ in 0..stop_after {
            let mut stream = TcpStream::connect(endpoint).expect("connect test client");
            let wire = GraftPostSendWireRequest {
                capability_base64url: capability.to_base64url(),
                request: GraftPostSendRequest {
                    event: request_event(),
                    kind: NudgeKind::Steer,
                    rendered_nudge: "review failing smoke lane".to_string(),
                },
            };
            write_graft_post_send_message(
                &mut stream,
                &wire,
                "write queued request",
                "queued request too large",
            )
            .expect("queue request before driving the receiver loop");
            client_streams.push(stream);
        }
        let mut receiver = RegisteredGraftReceiver::new(listener, &ctx);
        let _ = receiver.announce();
        let bounded = BoundedHostNudgeInjector::spawn(injector.clone(), ResultWait::UntilComplete);
        let mut lease_backoff =
            super::LeaseRefreshBackoff::new(tokio::time::Instant::now().into_std());
        let mut listener = Some(receiver);
        for step in 1..=(stop_after + 2) {
            before_step(step);
            tokio::time::advance(Duration::from_secs(30)).await;
            let current = listener.take().expect("receiver listener is present");
            let now = || tokio::time::Instant::now().into_std();
            let next =
                super::receiver_loop_iteration(&ctx, &bounded, current, &mut lease_backoff, &now)
                    .expect("receiver loop iteration");
            let Some(next) = next else {
                break;
            };
            listener = Some(next);
        }
        assert!(
            listener.is_none(),
            "receiver loop stops after injected nudges"
        );
        super::set_session_state(
            &snapshot,
            GraftSessionState::Closed,
            ctx.observability.as_ref(),
        )
        .expect("close driven receiver session");

        DrivenReceiver {
            client_streams,
            snapshot,
            injector_calls,
            lease_events,
        }
    }

    fn stop_receiver(
        stop_tx: std::sync::mpsc::Sender<()>,
        join: std::thread::JoinHandle<Result<(), AtmError>>,
        wake: TestWake,
    ) {
        // The non-blocking accept loop observes the stop signal within one poll
        // interval, so no wake-by-connect is required to unblock shutdown.
        stop_tx.send(()).expect("stop");
        wake.send(()).expect("wake stopped receiver");
        join.join()
            .expect("receiver thread")
            .expect("join receiver");
    }

    #[tokio::test(start_paused = true)]
    async fn receive_loop_runs_on_test_thread_and_stops_after_injected_nudges() {
        let paths = test_paths();
        let (stop_tx, stop_rx) = mpsc::channel();
        let listener = bind_receiver(&paths, None).expect("bind receiver");
        let endpoint = listener.local_addr().expect("receiver endpoint");
        let capability = listener.capability().clone();
        let mut client = TcpStream::connect(endpoint).expect("connect client");
        let wire = GraftPostSendWireRequest {
            capability_base64url: capability.to_base64url(),
            request: GraftPostSendRequest {
                event: request_event(),
                kind: NudgeKind::Steer,
                rendered_nudge: "review failing smoke lane".to_string(),
            },
        };
        write_graft_post_send_message(
            &mut client,
            &wire,
            "write test request",
            "test request too large",
        )
        .expect("write request before driving receive loop");
        let injector = Arc::new(StopAfterNInjector {
            calls: Arc::new(AtomicUsize::new(0)),
            stop_after: 1,
            stop_tx,
        });
        let snapshot = Arc::new(RwLock::new(SessionSnapshot {
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            state: GraftSessionState::Listening,
        }));
        let ctx = GraftReceiverLoopContext {
            graft_root: paths.workspace_root,
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            owner_chat_id: None,
            client: None,
            snapshot: Arc::clone(&snapshot),
            injector: injector.clone(),
            lease_wait: ResultWait::UntilComplete,
            observability: Arc::new(NoopObservability),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: None,
        };
        let mut registered = RegisteredGraftReceiver::new(listener, &ctx);
        let _ = registered.announce();
        let bounded = BoundedHostNudgeInjector::spawn(injector.clone(), ResultWait::UntilComplete);

        super::serve_registered_receiver_with_clock(&ctx, &bounded, registered, &Instant::now)
            .expect("receive loop stops after one injected nudge");

        assert_eq!(injector.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            read_graft_post_send_message::<GraftPostSendResponse>(
                &mut client,
                "read test response",
                "test response too large",
            )
            .expect("delivery response"),
            GraftPostSendResponse::Delivered
        );
        assert_eq!(
            read_snapshot(&snapshot).expect("snapshot").state,
            GraftSessionState::Listening
        );
    }

    #[test]
    fn load_config_reads_graft_enabled_and_defaults() {
        let tempdir = TempDir::new().expect("tempdir");
        fs::write(
            tempdir.path().join(".atm.toml"),
            "[atm.graft]\nenabled = true\n",
        )
        .expect("write config");
        assert!(
            load_graft_config(tempdir.path())
                .expect("graft config")
                .expect("config")
                .enabled
        );
    }

    #[test]
    fn receiver_ready_latch_signals_and_waits() {
        let latch = ReceiverReadyLatch::new();
        latch.signal_listening().expect("signal");
        latch
            .wait_until_listening(RECEIVE_LOOP_READY_DEADLINE)
            .expect("wait");
    }

    #[test]
    fn receiver_ready_latch_reports_a_worker_exit_without_burning_the_deadline() {
        let mut latch = ReceiverReadyLatch::new();
        // A receive loop that fails before signaling readiness drops its
        // notifier. The latch must observe that immediately instead of
        // waiting out `RECEIVE_LOOP_READY_DEADLINE` and reporting a bare,
        // causeless timeout.
        drop(latch.notifier());
        let error = latch
            .wait_until_listening(RECEIVE_LOOP_READY_DEADLINE)
            .expect_err("a dropped notifier must not be reported as readiness");
        assert_eq!(error.code(), AtmErrorCode::InternalError);
        assert!(
            error
                .message()
                .contains("exited before signaling readiness"),
            "unexpected latch diagnostic: {}",
            error.message()
        );
    }

    #[test]
    fn receiver_recovery_delays_observe_stop_without_waiting_for_backoff() {
        let (stop_tx, stop_rx) = mpsc::channel();
        stop_tx.send(()).expect("request stop");
        assert!(wait_for_stop_or_delay(&stop_rx, Duration::from_secs(1)));
    }

    #[test]
    fn receiver_listener_removes_a_stale_legacy_endpoint_artifact() {
        let paths = test_paths();
        let endpoint_path = legacy_endpoint_path(&paths);
        fs::create_dir_all(endpoint_path.parent().expect("legacy endpoint parent"))
            .expect("create legacy endpoint parent");
        fs::write(&endpoint_path, b"stale endpoint").expect("write stale endpoint");
        let listener = bind_receiver(&paths, None).expect("bind listener");
        assert!(
            !endpoint_path.exists(),
            "bind should remove an obsolete endpoint artifact"
        );
        drop(listener);
        assert!(
            paths
                .workspace_root
                .join(format!(".atm/graft/{TEST_TEAM}/{TEST_QA}.lock"))
                .exists(),
            "the ownership lock file remains after receiver shutdown"
        );
    }

    #[test]
    fn bounded_host_nudge_injector_timeout_does_not_wedge_future_delivery() {
        let (gate_tx, gate_rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let mut injector = BoundedHostNudgeInjector::spawn_with_wait(
            Arc::new(FirstCallBlocksInjector {
                first_call_gate: Mutex::new(Some(gate_rx)),
                first_started: started_tx,
                call_count: AtomicUsize::new(0),
            }) as Arc<dyn HostNudgeInjector>,
            ResultWait::Bounded(Duration::ZERO),
        );

        let first_error = injector
            .inject_nudge(&request_nudge())
            .expect_err("first delivery should time out");
        assert_eq!(first_error.code(), AtmErrorCode::WaitTimeout);
        started_rx.recv().expect("first helper started");
        injector.wait = ResultWait::UntilComplete;

        injector
            .inject_nudge(&request_nudge())
            .expect("second delivery should use a fresh helper thread");

        gate_tx.send(()).expect("release blocked first helper");
    }

    #[test]
    fn cron_nudge_wait_returns_receipt_or_unknown_on_immediate_timeout() {
        let budget = Arc::new(HelperThreadBudget::new(1));
        let (ready_tx, ready_rx) = mpsc::channel();
        ready_tx
            .send(Ok(
                atm_core::boundary::DeliveryReceipt::RecipientUnavailable,
            ))
            .expect("send ready receipt");
        assert_eq!(
            super::receive_host_cron_nudge_result(ready_rx, &budget, ResultWait::UntilComplete),
            atm_core::boundary::DeliveryReceipt::RecipientUnavailable
        );

        let (_pending_tx, pending_rx) = mpsc::channel();
        assert!(matches!(
            super::receive_host_cron_nudge_result(
                pending_rx,
                &budget,
                ResultWait::Bounded(Duration::ZERO),
            ),
            atm_core::boundary::DeliveryReceipt::Unknown { .. }
        ));
    }

    #[test]
    fn helper_budget_failed_acquire_leaves_inflight_unchanged() {
        let budget = Arc::new(HelperThreadBudget::new(0));
        assert!(budget.try_acquire().is_none());
        assert_eq!(budget.inflight(), 0);
    }

    #[test]
    fn helper_budget_concurrent_acquires_never_exceed_limit() {
        let budget = Arc::new(HelperThreadBudget::new(MAX_HOST_NUDGE_HELPERS));
        let workers = MAX_HOST_NUDGE_HELPERS * 4;
        let start = Arc::new(Barrier::new(workers + 1));
        let release = Arc::new(Barrier::new(workers + 1));
        let (result_tx, result_rx) = mpsc::channel();
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let budget = Arc::clone(&budget);
            let start = Arc::clone(&start);
            let release = Arc::clone(&release);
            let result_tx = result_tx.clone();
            handles.push(std::thread::spawn(move || {
                start.wait();
                let permit = budget.try_acquire();
                result_tx
                    .send(permit.is_some())
                    .expect("send acquire result");
                release.wait();
                drop(permit);
            }));
        }
        start.wait();
        drop(result_tx);
        let acquired = (0..workers)
            .map(|_| result_rx.recv().expect("receive acquire result"))
            .filter(|acquired| *acquired)
            .count();
        assert!(acquired <= MAX_HOST_NUDGE_HELPERS);
        assert_eq!(budget.inflight(), acquired);
        release.wait();
        for handle in handles {
            handle.join().expect("join acquire worker");
        }
        assert_eq!(budget.inflight(), 0);
    }

    #[test]
    fn helper_permit_drop_releases_exactly_one_slot() {
        let budget = Arc::new(HelperThreadBudget::new(2));
        let permit = budget.try_acquire().expect("first permit");
        assert_eq!(budget.inflight(), 1);
        drop(permit);
        assert_eq!(budget.inflight(), 0);
    }

    #[test]
    fn helper_permit_survives_budget_drop() {
        let budget = Arc::new(HelperThreadBudget::new(1));
        let inflight = Arc::clone(&budget.inflight);
        let permit = budget.try_acquire().expect("permit");
        drop(budget);
        assert_eq!(inflight.load(Ordering::SeqCst), 1);
        drop(permit);
        assert_eq!(inflight.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn bounded_host_nudge_injector_caps_helper_growth_under_repeated_hangs() {
        let (release_tx, release_rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let blocking_injector = Arc::new(AlwaysBlocksInjector {
            release: Mutex::new(release_rx),
            started: started_tx,
            entered: Arc::new(AtomicBool::new(false)),
            call_count: AtomicUsize::new(0),
        });
        let injector = BoundedHostNudgeInjector::spawn_with_wait(
            Arc::clone(&blocking_injector) as Arc<dyn HostNudgeInjector>,
            ResultWait::Bounded(Duration::ZERO),
        );

        for _ in 0..MAX_HOST_NUDGE_HELPERS {
            let error = injector
                .inject_nudge(&request_nudge())
                .expect_err("blocked helper should time out");
            assert_eq!(error.code(), AtmErrorCode::WaitTimeout);
            started_rx
                .recv()
                .expect("blocked helper signal")
                .expect("blocked helper started");
        }

        let error = injector
            .inject_nudge(&request_nudge())
            .expect_err("helper budget should eventually cap repeated hangs");
        assert_eq!(error.code(), AtmErrorCode::WaitTimeout);
        assert!(
            error
                .message()
                .contains("graft host nudge helper budget is exhausted"),
            "{error:?}"
        );
        assert_eq!(
            blocking_injector.call_count.load(Ordering::SeqCst),
            MAX_HOST_NUDGE_HELPERS
        );

        for _ in 0..MAX_HOST_NUDGE_HELPERS {
            release_tx.send(()).expect("release blocked helper");
        }
    }

    #[test]
    fn receiver_loop_delivers_direct_nudge_and_returns_ack_under_repeated_load() {
        let paths = test_paths();
        let injector = Arc::new(RecordingInjector::default());
        let (stop_tx, join, snapshot, (endpoint, capability), wake) = spawn_receiver(
            paths.workspace_root.clone(),
            injector.clone() as Arc<dyn HostNudgeInjector>,
        );

        for _ in 0..100 {
            let response = deliver_request_with_wake(endpoint, &capability, request_event(), &wake);
            assert_eq!(response, GraftPostSendResponse::Delivered);
        }
        let nudges = injector.nudges.lock().expect("nudges lock");
        assert_eq!(nudges.len(), 100);
        assert_eq!(nudges[0].body, "<atm>test nudge</atm>");
        assert_eq!(
            read_snapshot(&snapshot).expect("snapshot").state,
            GraftSessionState::Listening
        );

        stop_receiver(stop_tx, join, wake);
    }

    #[test]
    fn delivery_wakes_again_after_controlled_empty_accepts() {
        let paths = test_paths();
        let injector = Arc::new(RecordingInjector::default());
        // The first empty poll parks the loop; two more emulate readiness
        // arriving only after the test has sent its initial wake.
        let forced_empty = Arc::new(AtomicUsize::new(3));
        let (stop_tx, join, _snapshot, (endpoint, capability), wake) =
            spawn_receiver_with_forced_empty(
                paths.workspace_root.clone(),
                injector.clone(),
                None,
                Some(Arc::clone(&forced_empty)),
                false,
            );
        assert_eq!(
            deliver_request_with_wake(endpoint, &capability, request_event(), &wake),
            GraftPostSendResponse::Delivered
        );
        assert_eq!(forced_empty.load(Ordering::SeqCst), 0);
        assert_eq!(injector.nudges.lock().expect("nudges lock").len(), 1);
        stop_receiver(stop_tx, join, wake);
    }

    #[test]
    fn receiver_panic_signals_waiter_without_a_timer() {
        let (wake, _wake_rx) = test_wake();
        let (watcher, waiter) = mpsc::channel();
        wake.watch_exit(watcher);
        let join = std::thread::spawn(move || {
            run_test_receiver(wake, || panic!("injected receiver panic"))
        });
        let reason = waiter
            .recv()
            .expect("receiver exit signal")
            .expect_err("receiver panicked");
        assert!(reason.contains("receiver panicked"));
        assert!(join.join().is_err());
    }

    #[test]
    fn delivery_returns_typed_error_when_receiver_exits_before_response() {
        let paths = test_paths();
        let injector = Arc::new(RecordingInjector::default());
        let (_stop_tx, join, _snapshot, (endpoint, capability), wake) =
            spawn_receiver_with_forced_empty(
                paths.workspace_root.clone(),
                injector,
                None,
                None,
                true,
            );
        let (watcher, wake_waiter) = mpsc::channel();
        wake.watch_exit(watcher);
        let error = try_deliver_request_with_wake(endpoint, &capability, request_event(), &wake)
            .expect_err("receiver failure must terminate delivery");
        let exit = wake_waiter
            .recv()
            .expect("receiver exit signal")
            .expect_err("receiver failed");
        assert!(exit.contains("injected receiver failure before response"));
        assert_eq!(
            error.code(),
            atm_core::error::AtmErrorCode::DaemonUnavailable
        );
        let receiver_error = join
            .join()
            .expect("receiver thread")
            .expect_err("injected receiver failure");
        assert!(
            receiver_error
                .message()
                .contains("injected receiver failure before response")
        );
        assert!(
            wake.state
                .lock()
                .expect("test wake state")
                .receiver_exit
                .is_some()
        );
    }

    #[test]
    fn hard_accept_failure_rebinds_and_resumes_authenticated_delivery() {
        let paths = test_paths();
        let injector = Arc::new(RecordingInjector::default());
        let (stop_tx, stop_rx) = mpsc::channel();
        let snapshot = Arc::new(RwLock::new(SessionSnapshot {
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            state: GraftSessionState::Degraded,
        }));
        let ctx = GraftReceiverLoopContext {
            graft_root: paths.workspace_root.clone(),
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            owner_chat_id: None,
            client: None,
            snapshot: Arc::clone(&snapshot),
            injector: injector.clone() as Arc<dyn HostNudgeInjector>,
            lease_wait: ResultWait::Bounded(GRAFT_LEASE_CALL_DEADLINE),
            observability: Arc::new(NoopObservability),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: None,
        };
        let listener = bind_receiver(&paths, None).expect("bind initial listener");
        let listener = RegisteredGraftReceiver::new(listener, &ctx);

        let listener = recover_after_poll_accept_error(
            &ctx,
            listener,
            &AtmError::daemon_unavailable("simulated hard accept failure"),
        )
        .expect("recover after hard accept failure")
        .expect("rebind after hard accept failure");
        assert_eq!(
            read_snapshot(&snapshot)
                .expect("read post-rebind snapshot")
                .state,
            GraftSessionState::Listening,
            "only a successful rebind returns the session to Listening"
        );
        let endpoint = listener.listener.local_addr().expect("rebound endpoint");
        let capability = listener.listener.capability().clone();
        // Serve the actual rebound listener; empty accepts are reported to the
        // test, which supplies the next wake without a timer or polling guess.
        let (wake, wake_rx) = test_wake();
        let poll_events = wake.events_tx.clone();
        let exit_wake = wake.clone();
        let loop_injector = injector.clone();
        let join = std::thread::spawn(move || {
            super::TEST_LEASE_WAKE.with(|slot| *slot.borrow_mut() = Some(wake_rx));
            super::TEST_POLL_EVENTS.with(|slot| *slot.borrow_mut() = Some(poll_events));
            let bounded =
                BoundedHostNudgeInjector::spawn_with_wait(loop_injector, ResultWait::UntilComplete);
            run_test_receiver(exit_wake, || {
                super::serve_registered_receiver(&ctx, &bounded, listener)
            })
        });
        let response = deliver_request_with_wake(endpoint, &capability, request_event(), &wake);
        assert_eq!(response, GraftPostSendResponse::Delivered);
        stop_receiver(stop_tx, join, wake);
        assert_eq!(injector.nudges.lock().expect("nudges lock").len(), 1);
    }

    #[test]
    fn receiver_recovery_marks_session_degraded_when_rebind_fails() {
        let paths = test_paths();
        let (stop_tx, stop_rx) = mpsc::channel();
        let snapshot = Arc::new(RwLock::new(SessionSnapshot {
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            state: GraftSessionState::Listening,
        }));
        let ctx = GraftReceiverLoopContext {
            graft_root: paths.workspace_root,
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            owner_chat_id: None,
            client: None,
            snapshot: Arc::clone(&snapshot),
            injector: Arc::new(RecordingInjector::default()),
            lease_wait: ResultWait::Bounded(GRAFT_LEASE_CALL_DEADLINE),
            observability: Arc::new(NoopObservability),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: None,
        };
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_in_recovery = Arc::clone(&attempts);
        let recovery = std::thread::spawn(move || {
            super::TEST_REBIND.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |ctx| {
                    assert_eq!(
                        read_snapshot(&ctx.snapshot)
                            .expect("read rebind snapshot")
                            .state,
                        GraftSessionState::Degraded,
                        "rebind must start only after publishing Degraded"
                    );
                    attempts_in_recovery.fetch_add(1, Ordering::SeqCst);
                    stop_tx.send(()).expect("stop recovery");
                    Err(AtmError::daemon_unavailable("simulated rebind failure"))
                }))
            });
            let listener = recover_graft_receiver(&ctx)?;
            assert!(
                listener.is_none(),
                "stop must end recovery without a listener"
            );
            Ok::<(), AtmError>(())
        });
        recovery
            .join()
            .expect("join recovery thread")
            .expect("recovery result");
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(
            read_snapshot(&snapshot).expect("read retry snapshot").state,
            GraftSessionState::Degraded
        );
    }

    #[test]
    fn receiver_recovery_circuit_escalates_after_a_bounded_recovery_window() {
        let started = Instant::now();
        let mut circuit = ReceiverRecoveryCircuit::new(started);

        assert!(!circuit.is_exhausted(started));
        assert!(!circuit.warning_due(started));
        assert!(circuit.warning_due(started + GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY));
        assert!(!circuit.warning_due(
            started
                + GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY
                + GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY
                - Duration::from_millis(1)
        ));
        assert!(circuit.warning_due(
            started
                + GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY
                + GRAFT_RECEIVER_RECOVERY_WARN_INITIAL_DELAY
        ));
        assert!(circuit.is_exhausted(started + GRAFT_RECEIVER_RECOVERY_MAX_DURATION));

        circuit.reset(started + GRAFT_RECEIVER_RECOVERY_MAX_DURATION);
        assert!(!circuit.is_exhausted(started + GRAFT_RECEIVER_RECOVERY_MAX_DURATION));
        assert!(!circuit.warning_due(started + GRAFT_RECEIVER_RECOVERY_MAX_DURATION));
    }

    #[test]
    fn receiver_loop_returns_typed_error_when_injector_fails() {
        let paths = test_paths();
        let (stop_tx, join, snapshot, (endpoint, capability), wake) =
            spawn_receiver(paths.workspace_root.clone(), Arc::new(FailingInjector));

        let response = deliver_request_with_wake(endpoint, &capability, request_event(), &wake);

        match response {
            GraftPostSendResponse::Delivered => panic!("expected typed failure response"),
            GraftPostSendResponse::Error(error) => {
                assert_eq!(error.code(), AtmErrorCode::PostSendGraftUnavailable);
                assert_eq!(
                    error.message(),
                    "Repair the configured post-send target and retry if delivery is required."
                );
            }
        }
        assert_eq!(
            read_snapshot(&snapshot).expect("snapshot").state,
            GraftSessionState::Listening
        );

        stop_receiver(stop_tx, join, wake);
    }

    // ---------------------------------------------------------------------
    // AQ1.6 QA-1 fixes: dead-code refresh wiring, missing AC tests (AC2, AC3,
    // AC5, AC6, AC7), and rust-service-hardening RSH-001/RSH-002.
    // ---------------------------------------------------------------------

    #[derive(Clone)]
    struct FakeLease {
        endpoint: SocketAddr,
        capability: LocalCapability,
        owner_generation: OwnerGeneration,
    }

    /// Deterministic in-memory daemon-registry test double wired through
    /// [`GraftClient::from_fake_transport_for_test`]. It implements the same
    /// `register` (unconditional upsert) / `refresh` (owner-checked,
    /// `NotOwner` on mismatch or absence) / `unregister` (owner-checked,
    /// idempotent on an absent row) contract as
    /// `SqliteGraftReceiverEndpointStore`, so runtime.rs's lease lifecycle
    /// can be exercised without a real daemon or database.
    #[derive(Default)]
    struct FakeGraftRegistry {
        leases: Mutex<HashMap<(TeamName, AgentName), FakeLease>>,
        online: AtomicBool,
        registrations: AtomicUsize,
        refreshes: AtomicUsize,
        refresh_failures: AtomicUsize,
    }

    impl FakeGraftRegistry {
        fn new(online: bool) -> Arc<Self> {
            let registry = Arc::new(Self::default());
            registry.online.store(online, Ordering::SeqCst);
            registry
        }

        fn set_online(&self, online: bool) {
            self.online.store(online, Ordering::SeqCst);
        }

        /// Seeds a lease directly, bypassing `register`, to model a stale
        /// lease left behind by a SIGKILLed receiver that will never run
        /// another tick of its own.
        fn seed_stale_lease(
            &self,
            team: TeamName,
            agent: AgentName,
            owner_generation: OwnerGeneration,
        ) {
            self.leases.lock().expect("leases").insert(
                (team, agent),
                FakeLease {
                    endpoint: "127.0.0.1:1".parse().expect("endpoint"),
                    capability: LocalCapability::generate().expect("capability"),
                    owner_generation,
                },
            );
        }

        fn lease(&self, team: &TeamName, agent: &AgentName) -> Option<FakeLease> {
            self.leases
                .lock()
                .expect("leases")
                .get(&(team.clone(), agent.clone()))
                .cloned()
        }

        fn remove_lease(&self, team: &TeamName, agent: &AgentName) {
            self.leases
                .lock()
                .expect("leases")
                .remove(&(team.clone(), agent.clone()));
        }

        fn registration_count(&self) -> usize {
            self.registrations.load(Ordering::SeqCst)
        }

        fn refresh_count(&self) -> usize {
            self.refreshes.load(Ordering::SeqCst)
        }

        fn refresh_failure_count(&self) -> usize {
            self.refresh_failures.load(Ordering::SeqCst)
        }

        fn client(self: &Arc<Self>) -> GraftClient {
            let registry = Arc::clone(self);
            GraftClient::from_fake_transport_for_test(Arc::new(FakeClientTransport::new(
                move |request| registry.handle(request),
            )))
        }

        fn handle(&self, request: RequestEnvelope) -> Result<ResponseEnvelope, AtmError> {
            if !self.online.load(Ordering::SeqCst) {
                if matches!(
                    request,
                    RequestEnvelope::GraftReceiverRefresh(_)
                        | RequestEnvelope::CompatibilityPreflight(_)
                ) {
                    self.refresh_failures.fetch_add(1, Ordering::SeqCst);
                }
                return Err(AtmError::daemon_unavailable(
                    "fake graft registry is offline",
                ));
            }
            match request {
                RequestEnvelope::CompatibilityPreflight(_) => Ok(compatible_response()),
                RequestEnvelope::GraftReceiverRegister(registration) => {
                    self.registrations.fetch_add(1, Ordering::SeqCst);
                    self.leases.lock().expect("leases").insert(
                        (registration.team, registration.agent),
                        FakeLease {
                            endpoint: registration.endpoint,
                            capability: registration.capability,
                            owner_generation: registration.owner_generation,
                        },
                    );
                    Ok(ResponseEnvelope::GraftReceiverRegister)
                }
                RequestEnvelope::GraftReceiverRefresh(request) => {
                    let leases = self.leases.lock().expect("leases");
                    match leases.get(&(request.team.clone(), request.agent.clone())) {
                        Some(lease) if lease.owner_generation == request.owner_generation => {
                            self.refreshes.fetch_add(1, Ordering::SeqCst);
                            Ok(ResponseEnvelope::GraftReceiverRefresh)
                        }
                        Some(_) => {
                            self.refresh_failures.fetch_add(1, Ordering::SeqCst);
                            Err(AtmError::new(
                                AtmErrorCode::GraftReceiverNotOwner,
                                "fake graft registry: not owner",
                            ))
                        }
                        None => {
                            self.refresh_failures.fetch_add(1, Ordering::SeqCst);
                            Err(AtmError::new(
                                AtmErrorCode::GraftReceiverNotRegistered,
                                "fake graft registry: lease absent",
                            ))
                        }
                    }
                }
                RequestEnvelope::GraftReceiverUnregister(request) => {
                    let mut leases = self.leases.lock().expect("leases");
                    match leases.get(&(request.team.clone(), request.agent.clone())) {
                        Some(lease) if lease.owner_generation == request.owner_generation => {
                            leases.remove(&(request.team, request.agent));
                            Ok(ResponseEnvelope::GraftReceiverUnregister)
                        }
                        Some(_) => Err(AtmError::new(
                            AtmErrorCode::GraftReceiverNotOwner,
                            "fake graft registry: not owner",
                        )),
                        None => Ok(ResponseEnvelope::GraftReceiverUnregister),
                    }
                }
                other => panic!("fake graft registry received an unexpected request: {other:?}"),
            }
        }
    }

    // AC1 (ATM-QA-101 / ATM-QA-AQ16-001): bind with a reachable daemon
    // registers exactly one lease whose team/agent (via the registry's
    // lookup key), endpoint, capability, and owner generation literally
    // match the bound listener's in-memory accessors — not merely a
    // registration count and a generation-equality check incidental to a
    // different scenario (AC5's displacement test asserts inequality
    // against a *stale* lease, never equality against the bind inputs
    // themselves). AQ1.8 retires the on-disk endpoint record entirely, so
    // the registry lease (asserted below) is now the only durable ground
    // truth `bind()` publishes; there is no file left to cross-diff against.
    #[test]
    fn ac1_bind_with_reachable_daemon_registers_lease_matching_bind_inputs() {
        let paths = test_paths();
        let registry = FakeGraftRegistry::new(true);
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_QA);
        let (_stop_tx, stop_rx) = mpsc::channel();
        let snapshot = Arc::new(RwLock::new(SessionSnapshot {
            team: team.clone(),
            agent: agent.clone(),
            state: GraftSessionState::Listening,
        }));
        let listener = bind_receiver(&paths, None).expect("bind listener");
        let expected_endpoint = listener.local_addr().expect("bound endpoint");
        let expected_capability = listener.capability().clone();
        let expected_generation = listener.owner_generation().clone();

        let ctx = GraftReceiverLoopContext {
            graft_root: paths.workspace_root.clone(),
            team: team.clone(),
            agent: agent.clone(),
            owner_chat_id: None,
            client: Some(Arc::new(registry.client()) as Arc<dyn GraftReceiverLeaseClient>),
            snapshot,
            injector: Arc::new(RecordingInjector::default()) as Arc<dyn HostNudgeInjector>,
            lease_wait: ResultWait::Bounded(GRAFT_LEASE_CALL_DEADLINE),
            observability: Arc::new(NoopObservability),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: None,
        };
        let mut receiver = RegisteredGraftReceiver::new(listener, &ctx);
        receiver.announce().expect("announce this generation");

        assert_eq!(
            registry.registration_count(),
            1,
            "bind with a reachable daemon must register exactly one lease"
        );
        let lease = registry
            .lease(&team, &agent)
            .expect("the announced lease must be registered under (team, agent)");
        assert_eq!(
            lease.endpoint, expected_endpoint,
            "the registered lease's endpoint must literally match the bound listener's endpoint"
        );
        assert_eq!(
            lease.capability, expected_capability,
            "the registered lease's capability must literally match the bound listener's capability"
        );
        assert_eq!(
            lease.owner_generation, expected_generation,
            "the registered lease's owner generation must literally match the bound listener's generation"
        );
    }

    // AC2: bind with the daemon down succeeds (AQ1.8: the receiver has no
    // file record to fall back on at all — the loopback bind and flock
    // acquisition alone keep it functional), and the next tick after the
    // daemon returns registers the lease with no manual step.
    #[tokio::test(start_paused = true)]
    async fn ac2_bind_with_daemon_down_succeeds_and_registers_once_daemon_returns() {
        let paths = test_paths();
        let registry = FakeGraftRegistry::new(false);
        let registry_for_clock = Arc::clone(&registry);
        let mut receiver = drive_receiver_on_test_thread(
            paths.workspace_root.clone(),
            registry.client(),
            1,
            move |step| {
                if step == 1 {
                    registry_for_clock.set_online(true);
                }
            },
        )
        .await;
        receiver.expect_lease_event("ok", GraftSessionState::Listening);
        receiver.assert_all_delivered();
        assert_eq!(receiver.injector_calls.load(Ordering::SeqCst), 1);
        assert_eq!(registry.registration_count(), 1);
    }

    // AC3: daemon restart with a live receiver — the lease persists across a
    // reopened store and refresh ticks keep advancing `last_seen_at` without
    // any receiver-side action.
    #[tokio::test(start_paused = true)]
    async fn ac3_daemon_restart_persists_lease_and_refresh_keeps_advancing_last_seen() {
        let paths = test_paths();
        let db_path = paths._tempdir.path().join("graft-registry.sqlite3");
        // Uses the same test-support seam (`atm-runtime-test-support`) that
        // `atm-http-runtime`'s own replacement-router tests use to reach a
        // real SQLite-backed store: `atm-graft` may not depend on
        // `atm-storage-rusqlite` directly (repository boundary lint).
        let store: Arc<Mutex<Arc<dyn atm_core::AsyncGraftReceiverEndpointStore + Send + Sync>>> =
            Arc::new(Mutex::new(
                atm_runtime_test_support::open_graft_receiver_endpoint_store(&db_path)
                    .expect("open sqlite-backed graft receiver endpoint store"),
            ));
        let handler_store = Arc::clone(&store);
        let client = GraftClient::from_fake_transport_for_test(Arc::new(FakeClientTransport::new(
            move |request| match request {
                RequestEnvelope::CompatibilityPreflight(_) => Ok(compatible_response()),
                RequestEnvelope::GraftReceiverRegister(registration) => handler_store
                    .lock()
                    .expect("store")
                    .register(
                        &registration,
                        "2026-01-01T00:00:00Z"
                            .parse::<atm_core::types::IsoTimestamp>()
                            .expect("timestamp")
                            .into_inner(),
                    )
                    .map(|()| ResponseEnvelope::GraftReceiverRegister)
                    .map_err(atm_core::graft_store_error),
                RequestEnvelope::GraftReceiverRefresh(request) => handler_store
                    .lock()
                    .expect("store")
                    .refresh(
                        &request.team,
                        &request.agent,
                        &request.owner_generation,
                        "2026-01-01T00:00:01Z"
                            .parse::<atm_core::types::IsoTimestamp>()
                            .expect("timestamp")
                            .into_inner(),
                    )
                    .map(|()| ResponseEnvelope::GraftReceiverRefresh)
                    .map_err(atm_core::graft_store_error),
                RequestEnvelope::GraftReceiverUnregister(request) => handler_store
                    .lock()
                    .expect("store")
                    .unregister(&request.team, &request.agent, &request.owner_generation)
                    .map(|()| ResponseEnvelope::GraftReceiverUnregister)
                    .map_err(atm_core::graft_store_error),
                other => panic!("unexpected request in AC3 harness: {other:?}"),
            },
        )));

        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_QA);
        let team_for_clock = team.clone();
        let agent_for_clock = agent.clone();
        let before_restart = Arc::new(Mutex::new(None));
        let before_for_clock = Arc::clone(&before_restart);
        let after_refresh = Arc::new(Mutex::new(None));
        let after_for_clock = Arc::clone(&after_refresh);
        let store_for_clock = Arc::clone(&store);
        let mut receiver =
            drive_receiver_on_test_thread(paths.workspace_root.clone(), client, 1, move |step| {
                if step == 1 {
                    *before_for_clock.lock().expect("before restart") = store_for_clock
                        .lock()
                        .expect("store")
                        .lookup(&team_for_clock, &agent_for_clock)
                        .ok()
                        .flatten();
                    *store_for_clock.lock().expect("store") =
                        atm_runtime_test_support::open_graft_receiver_endpoint_store(&db_path)
                            .expect("reopen sqlite-backed graft receiver endpoint store");
                } else if step == 2 {
                    *after_for_clock.lock().expect("after refresh") = store_for_clock
                        .lock()
                        .expect("store")
                        .lookup(&team_for_clock, &agent_for_clock)
                        .ok()
                        .flatten();
                }
            })
            .await;

        receiver.expect_lease_event("ok", GraftSessionState::Listening);
        receiver.assert_all_delivered();
        let before_restart = before_restart
            .lock()
            .expect("before restart")
            .clone()
            .expect("lease before simulated restart");
        let after_refresh = after_refresh
            .lock()
            .expect("after refresh")
            .clone()
            .expect("lease refreshed after simulated restart");
        assert!(after_refresh.last_seen_at > before_restart.last_seen_at);
        assert_eq!(
            after_refresh.owner_generation, before_restart.owner_generation,
            "the same generation's lease must persist, not be replaced"
        );
    }

    // AC5: displacement is immediate, not window-gated. A stale lease left by
    // a SIGKILLed receiver (which never runs another tick) is replaced by the
    // very next bind's registration, not after ACTIVE_LEASE_WINDOW elapses.
    #[test]
    fn ac5_new_bind_displaces_a_stale_lease_left_by_a_sigkilled_receiver_without_delay() {
        let paths = test_paths();
        let registry = FakeGraftRegistry::new(true);
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_QA);
        let stale_generation =
            OwnerGeneration::new("01J00000000000000000000099").expect("generation");
        registry.seed_stale_lease(team.clone(), agent.clone(), stale_generation.clone());
        let stale_lease = registry.lease(&team, &agent).expect("seeded stale lease");

        let (stop_tx, join, _snapshot, _target, wake) = spawn_receiver_with_client(
            paths.workspace_root.clone(),
            Arc::new(RecordingInjector::default()),
            Some(registry.client()),
        );

        let lease = registry
            .lease(&team, &agent)
            .expect("a lease must exist after the successor's bind");
        assert_ne!(
            lease.owner_generation, stale_generation,
            "the successor bind must displace the stale generation immediately, \
             not after ACTIVE_LEASE_WINDOW elapses"
        );
        assert_ne!(
            lease.endpoint, stale_lease.endpoint,
            "the successor's fresh loopback endpoint must replace the stale one"
        );
        assert_ne!(
            lease.capability, stale_lease.capability,
            "the successor's freshly generated capability must replace the stale one"
        );
        assert_eq!(
            registry.registration_count(),
            1,
            "displacement happens on the successor's first registration tick"
        );

        stop_receiver(stop_tx, join, wake);
    }

    // Drive each due refresh tick explicitly so a foreign owner is installed
    // before the first tick and the no-more-refresh assertion needs no clock window.
    #[test]
    fn refresh_tick_observing_notowner_on_a_live_receiver_sets_displaced_and_stops_refreshing() {
        let paths = test_paths();
        let registry = FakeGraftRegistry::new(true);
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_QA);
        let injector = Arc::new(RecordingInjector::default());
        let (stop_tx, stop_rx) = mpsc::channel();
        let ctx = GraftReceiverLoopContext {
            graft_root: paths.workspace_root.clone(),
            team: team.clone(),
            agent: agent.clone(),
            owner_chat_id: None,
            client: Some(Arc::new(registry.client()) as Arc<dyn GraftReceiverLeaseClient>),
            snapshot: Arc::new(RwLock::new(SessionSnapshot {
                team: team.clone(),
                agent: agent.clone(),
                state: GraftSessionState::Listening,
            })),
            injector: injector.clone() as Arc<dyn HostNudgeInjector>,
            lease_wait: ResultWait::Bounded(GRAFT_LEASE_CALL_DEADLINE),
            observability: Arc::new(NoopObservability),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: None,
        };
        let listener = bind_receiver(&paths, None).expect("bind listener");
        let mut receiver = RegisteredGraftReceiver::new(listener, &ctx);
        receiver.announce().expect("announce receiver");
        let foreign_generation =
            OwnerGeneration::new("01J000000000000000000000CC").expect("generation");
        registry.seed_stale_lease(team.clone(), agent.clone(), foreign_generation.clone());
        let refreshes_before = registry.refresh_count();
        let failures_before = registry.refresh_failure_count();

        // A backoff whose first deadline has already elapsed makes each call
        // an explicit tick; the test never waits for elapsed wall-clock time.
        let mut due_tick = || {
            let mut backoff = super::LeaseRefreshBackoff::new(
                Instant::now() - super::lease_client::GRAFT_LEASE_REFRESH_INTERVAL,
            );
            super::tick_lease_refresh(&ctx, &mut receiver, &mut backoff);
        };
        due_tick();
        assert_eq!(registry.refresh_failure_count(), failures_before + 1);
        for _ in 0..3 {
            due_tick();
        }
        assert_eq!(registry.refresh_count(), refreshes_before);
        assert_eq!(registry.refresh_failure_count(), failures_before + 1);
        assert_eq!(registry.registration_count(), 1);
        assert_eq!(
            registry
                .lease(&team, &agent)
                .expect("foreign lease")
                .owner_generation,
            foreign_generation,
            "a displaced receiver must not disturb the foreign lease"
        );

        // Run the real receive loop with the already-displaced receiver and
        // verify it continues serving authenticated traffic.
        let endpoint = receiver.listener.local_addr().expect("endpoint");
        let capability = receiver.listener.capability().clone();
        let loop_injector = injector.clone();
        let (wake, wake_rx) = test_wake();
        let poll_events = wake.events_tx.clone();
        let exit_wake = wake.clone();
        let join = std::thread::spawn(move || {
            super::TEST_LEASE_WAKE.with(|slot| *slot.borrow_mut() = Some(wake_rx));
            super::TEST_POLL_EVENTS.with(|slot| *slot.borrow_mut() = Some(poll_events));
            let bounded =
                BoundedHostNudgeInjector::spawn_with_wait(loop_injector, ResultWait::UntilComplete);
            run_test_receiver(exit_wake, || {
                super::serve_registered_receiver(&ctx, &bounded, receiver)
            })
        });
        assert_eq!(
            deliver_request_with_wake(endpoint, &capability, request_event(), &wake),
            GraftPostSendResponse::Delivered
        );
        assert_eq!(injector.nudges.lock().expect("nudges lock").len(), 1);
        stop_receiver(stop_tx, join, wake);
        assert_eq!(registry.refresh_count(), refreshes_before);
        assert_eq!(registry.refresh_failure_count(), failures_before + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn rrg_graft_lease_restart_001_live_receiver_reannounces_after_lease_row_loss() {
        let paths = test_paths();
        let registry = FakeGraftRegistry::new(true);
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_QA);
        let generation = Arc::new(Mutex::new(None));
        let generation_for_clock = Arc::clone(&generation);
        let reannounced = Arc::new(Mutex::new(None));
        let reannounced_for_clock = Arc::clone(&reannounced);
        let registry_for_clock = Arc::clone(&registry);
        let team_for_clock = team.clone();
        let agent_for_clock = agent.clone();
        let mut receiver = drive_receiver_on_test_thread(
            paths.workspace_root.clone(),
            registry.client(),
            2,
            move |step| {
                if step == 1 {
                    *generation_for_clock.lock().expect("generation") = registry_for_clock
                        .lease(&team_for_clock, &agent_for_clock)
                        .map(|lease| lease.owner_generation);
                    registry_for_clock.remove_lease(&team_for_clock, &agent_for_clock);
                } else if step == 3 {
                    *reannounced_for_clock.lock().expect("reannounced lease") =
                        registry_for_clock.lease(&team_for_clock, &agent_for_clock);
                }
            },
        )
        .await;
        receiver.expect_lease_event("error", GraftSessionState::Listening);
        receiver.expect_lease_event("ok", GraftSessionState::Listening);
        receiver.assert_all_delivered();
        let generation = generation
            .lock()
            .expect("generation")
            .clone()
            .expect("initial lease");
        assert_eq!(
            reannounced
                .lock()
                .expect("reannounced lease")
                .clone()
                .expect("reannounced")
                .owner_generation,
            generation
        );
    }

    // AC6: sustained-load refresh. A receiver kept continuously busy
    // (back-to-back accepted connections, no idle iterations) still refreshes
    // on cadence — deliverable 2's per-iteration check is not gated behind
    // the idle-only arm that `handle_idle_graft_receiver` used to own.
    #[tokio::test(start_paused = true)]
    async fn ac6_sustained_connection_load_never_starves_the_lease_refresh_cadence() {
        let paths = test_paths();
        let registry = FakeGraftRegistry::new(true);
        let mut receiver = drive_receiver_on_test_thread(
            paths.workspace_root.clone(),
            registry.client(),
            2,
            |_| {},
        )
        .await;
        assert_eq!(registry.registration_count(), 1);
        ticks.wake.watch_exit(started_tx.clone());

        receiver.expect_lease_event("ok", GraftSessionState::Listening);
        receiver.expect_lease_event("ok", GraftSessionState::Listening);
        receiver.assert_all_delivered();
        assert_eq!(registry.refresh_count(), 2);
        assert_eq!(receiver.injector_calls.load(Ordering::SeqCst), 2);
    }

    // AC7: a refresh/republish failure injected mid-loop is logged and does
    // not terminate `listen_for_graft_nudges` — the receiver keeps accepting
    // connections on subsequent iterations after the injected failure.
    #[tokio::test(start_paused = true)]
    async fn ac7_refresh_failure_injected_mid_loop_never_terminates_the_accept_loop() {
        let paths = test_paths();
        let registry = FakeGraftRegistry::new(true);
        let registry_for_clock = Arc::clone(&registry);
        let mut receiver = drive_receiver_on_test_thread(
            paths.workspace_root.clone(),
            registry.client(),
            3,
            move |step| {
                if step == 1 {
                    registry_for_clock.set_online(false);
                } else if step == 3 {
                    registry_for_clock.set_online(true);
                }
            },
        )
        .await;
        receiver.expect_lease_event("error", GraftSessionState::Listening);
        receiver.expect_lease_event("error", GraftSessionState::Listening);
        receiver.expect_lease_event("ok", GraftSessionState::Listening);
        receiver.assert_all_delivered();
        assert!(registry.refresh_failure_count() >= 1);
        assert!(registry.refresh_count() >= 1);
        assert_eq!(
            receiver.snapshot.read().expect("snapshot lock").state,
            GraftSessionState::Closed,
            "the receiver accepts after a refresh failure and closes normally after stop"
        );
    }

    // rust-service-hardening RSH-001: a stalled (not merely slow) daemon must
    // not compound the loop's blocking refresh call with `Drop`'s blocking
    // unregister call past the outer receive-loop join deadline.
    #[test]
    fn rsh001_stalled_daemon_calls_never_delay_stop_past_the_join_deadline() {
        let paths = test_paths();
        let (refresh_started_tx, refresh_started_rx) = mpsc::sync_channel(1);
        let (refresh_release_tx, refresh_release_rx) = mpsc::channel();
        let refresh_release_rx = Arc::new(Mutex::new(refresh_release_rx));
        let (unregister_started_tx, unregister_started_rx) = mpsc::sync_channel(1);
        let (unregister_release_tx, unregister_release_rx) = mpsc::channel();
        let unregister_release_rx = Arc::new(Mutex::new(unregister_release_rx));
        let stalled_calls = Arc::new(AtomicUsize::new(0));
        let handler_calls = Arc::clone(&stalled_calls);
        let client = GraftClient::from_fake_transport_for_test(Arc::new(FakeClientTransport::new(
            move |request| match request {
                RequestEnvelope::CompatibilityPreflight(_) => Ok(compatible_response()),
                RequestEnvelope::GraftReceiverRegister(_) => {
                    Ok(ResponseEnvelope::GraftReceiverRegister)
                }
                RequestEnvelope::GraftReceiverRefresh(_) => {
                    handler_calls.fetch_add(1, Ordering::SeqCst);
                    refresh_started_tx.send(()).expect("signal stalled refresh");
                    refresh_release_rx
                        .lock()
                        .expect("refresh release lock")
                        .recv()
                        .expect("release stalled refresh");
                    Ok(ResponseEnvelope::GraftReceiverRefresh)
                }
                RequestEnvelope::GraftReceiverUnregister(_) => {
                    handler_calls.fetch_add(1, Ordering::SeqCst);
                    unregister_started_tx
                        .send(())
                        .expect("signal stalled unregister");
                    unregister_release_rx
                        .lock()
                        .expect("unregister release lock")
                        .recv()
                        .expect("release stalled unregister");
                    Ok(ResponseEnvelope::GraftReceiverUnregister)
                }
                other => panic!("unexpected request in RSH-001 harness: {other:?}"),
            },
        )));

        let (stop_tx, stop_rx) = mpsc::channel();
        let (target_tx, target_rx) = mpsc::sync_channel(1);
        let ctx = GraftReceiverLoopContext {
            graft_root: paths.workspace_root.clone(),
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            owner_chat_id: None,
            client: Some(Arc::new(client)),
            snapshot: Arc::new(RwLock::new(SessionSnapshot {
                team: TeamName::from_validated(TEST_TEAM),
                agent: AgentName::from_validated(TEST_QA),
                state: GraftSessionState::Listening,
            })),
            injector: Arc::new(RecordingInjector::default()),
            lease_wait: ResultWait::Bounded(GRAFT_LEASE_CALL_DEADLINE),
            observability: Arc::new(NoopObservability),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: Some(target_tx),
        };
        let start = Instant::now();
        let clock = Arc::new(Mutex::new(start));
        let clock_for_loop = Arc::clone(&clock);
        let (clock_initialized_tx, clock_initialized_rx) = mpsc::sync_channel(1);
        let clock_initialized_tx = Mutex::new(Some(clock_initialized_tx));
        let join = std::thread::spawn(move || {
            super::run_graft_receiver_loop_with_wait_and_clock(
                ctx,
                ResultWait::UntilComplete,
                move || {
                    if let Some(initialized_tx) = clock_initialized_tx
                        .lock()
                        .expect("clock initialization signal lock")
                        .take()
                    {
                        let _ = initialized_tx.send(());
                    }
                    *clock_for_loop.lock().expect("controlled clock lock")
                },
            )
        });
        let _target = target_rx
            .recv_timeout(RECEIVE_LOOP_READY_DEADLINE)
            .expect("receiver target");
        clock_initialized_rx
            .recv_timeout(RECEIVE_LOOP_READY_DEADLINE)
            .expect("receive loop initializes its lease clock");
        *clock.lock().expect("controlled clock lock") = start + Duration::from_secs(30);
        refresh_started_rx
            .recv()
            .expect("timed out waiting for periodic refresh to enter the stalled refresh call");

        let (action, refresh_deadline) = deadline_rx.recv().expect("refresh deadline registered");
        assert_eq!(action, "lease_refresh");
        stop_tx.send(()).expect("stop");
        ticks.wake.send(()).expect("wake stopped receiver");
        let join_clock = Arc::clone(&clock);
        let (joined_tx, joined_rx) = mpsc::channel();
        let join_waiter = std::thread::spawn(move || {
            super::TEST_JOIN_CLOCK.with(|slot| *slot.borrow_mut() = Some(join_clock));
            joined_tx
                .send(super::join_receive_loop_with_deadline(join))
                .expect("report join");
        });
        let (action, join_deadline) = deadline_rx.recv().expect("join deadline registered");
        assert_eq!(action, "join");
        assert!(
            refresh_deadline < join_deadline,
            "refresh must expire before the outer join deadline"
        );
        clock.advance_to(refresh_deadline);
        unregister_started_rx
            .recv()
            .expect("shutdown entered stalled unregister");
        let (action, unregister_deadline) =
            deadline_rx.recv().expect("unregister deadline registered");
        assert_eq!(action, "lease_unregister");
        assert!(
            unregister_deadline < join_deadline,
            "both lease deadlines must fit within the outer join deadline"
        );
        clock.advance_to(unregister_deadline);
        joined_rx
            .recv()
            .expect("join returned")
            .expect("receiver exits before join deadline");
        join_waiter.join().expect("join waiter thread");
        assert_eq!(
            stalled_calls.load(Ordering::SeqCst),
            2,
            "stop completes while both detached lease calls remain stalled"
        );

        // Release the detached helpers after observing both controlled stalls,
        // so this test neither relies on scheduler progress nor leaks workers.
        refresh_release_tx
            .send(())
            .expect("release stalled refresh");
        unregister_release_tx
            .send(())
            .expect("release stalled unregister");
    }

    #[tokio::test(start_paused = true)]
    async fn outer_join_expiry_uses_injected_zero_wait_while_unregister_is_gated() {
        let paths = test_paths();
        let (unregister_started_tx, unregister_started_rx) = mpsc::sync_channel(1);
        let (unregister_release_tx, unregister_release_rx) = mpsc::channel();
        let unregister_release_rx = Arc::new(Mutex::new(unregister_release_rx));
        let (unregister_done_tx, unregister_done_rx) = mpsc::sync_channel(1);
        let (closed_tx, closed_rx) = mpsc::sync_channel(1);
        let client = GraftClient::from_fake_transport_for_test(Arc::new(FakeClientTransport::new(
            move |request| match request {
                RequestEnvelope::CompatibilityPreflight(_) => Ok(compatible_response()),
                RequestEnvelope::GraftReceiverRegister(_) => {
                    Ok(ResponseEnvelope::GraftReceiverRegister)
                }
                RequestEnvelope::GraftReceiverUnregister(_) => {
                    unregister_started_tx
                        .send(())
                        .expect("signal unregister start");
                    unregister_release_rx
                        .lock()
                        .expect("unregister release lock")
                        .recv()
                        .expect("release gated unregister");
                    unregister_done_tx
                        .send(())
                        .expect("signal unregister completion");
                    Ok(ResponseEnvelope::GraftReceiverUnregister)
                }
                other => panic!("unexpected request in outer-join harness: {other:?}"),
            },
        )));
        let (stop_tx, stop_rx) = mpsc::channel();
        let (target_tx, target_rx) = mpsc::sync_channel(1);
        let snapshot = Arc::new(RwLock::new(SessionSnapshot {
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            state: GraftSessionState::Listening,
        }));
        let ctx = GraftReceiverLoopContext {
            graft_root: paths.workspace_root,
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_QA),
            owner_chat_id: None,
            client: Some(Arc::new(client)),
            snapshot,
            injector: Arc::new(RecordingInjector::default()),
            lease_wait: ResultWait::UntilComplete,
            observability: Arc::new(SessionStateSignal { closed: closed_tx }),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: Some(target_tx),
        };
        let join = std::thread::spawn(move || {
            super::run_graft_receiver_loop_with_wait(ctx, ResultWait::UntilComplete)
        });
        target_rx.recv().expect("listener is ready");
        stop_tx.send(()).expect("request stop");
        unregister_started_rx
            .recv()
            .expect("unregister reached its gate");

        let error = join_receive_loop_with_wait(join, ResultWait::Bounded(Duration::ZERO))
            .expect_err("zero wait expires while receiver cleanup is held");
        assert_eq!(error.code(), AtmErrorCode::DaemonUnavailable);
        assert!(error.message().contains("join deadline"));

        unregister_release_tx
            .send(())
            .expect("release unregister after expiry assertion");
        unregister_done_rx.recv().expect("unregister completes");
        closed_rx.recv().expect("receive loop closes");
    }

    // ATM-QA-006: dropping an already-superseded `RegisteredGraftReceiver`
    // wrapper (an old generation, after a newer generation has taken over
    // the lease elsewhere) must be a no-op against the daemon-lease path —
    // the store's `NotOwner` rejection is swallowed the same best-effort way
    // as any other unregister failure, never panicking and never touching
    // the newer generation's lease.
    #[test]
    fn drop_of_a_superseded_generation_is_a_noop_against_the_daemon_lease_path() {
        let paths = test_paths();
        let registry = FakeGraftRegistry::new(true);
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_QA);
        let (_stop_tx, stop_rx) = mpsc::channel();
        let snapshot = Arc::new(RwLock::new(SessionSnapshot {
            team: team.clone(),
            agent: agent.clone(),
            state: GraftSessionState::Listening,
        }));
        let ctx = GraftReceiverLoopContext {
            graft_root: paths.workspace_root.clone(),
            team: team.clone(),
            agent: agent.clone(),
            owner_chat_id: None,
            client: Some(Arc::new(registry.client()) as Arc<dyn GraftReceiverLeaseClient>),
            snapshot,
            injector: Arc::new(RecordingInjector::default()) as Arc<dyn HostNudgeInjector>,
            lease_wait: ResultWait::Bounded(GRAFT_LEASE_CALL_DEADLINE),
            observability: Arc::new(NoopObservability),
            stop_rx,
            ready_tx: None,
            receiver_target_tx: None,
        };
        let listener = bind_receiver(&paths, None).expect("bind listener");
        let mut receiver = RegisteredGraftReceiver::new(listener, &ctx);
        receiver.announce().expect("announce this generation");
        let own_generation = registry
            .lease(&team, &agent)
            .expect("lease registered")
            .owner_generation;

        // A newer generation displaces the lease elsewhere (e.g. a successor
        // bind after this process is SIGKILLed) while `receiver` is still
        // alive here in the test, modeling the exact race the finding
        // describes.
        let successor_generation =
            OwnerGeneration::new("01J000000000000000000000AA").expect("generation");
        assert_ne!(own_generation, successor_generation);
        registry.seed_stale_lease(team.clone(), agent.clone(), successor_generation.clone());

        // Dropping the superseded wrapper must not panic and must not
        // disturb the newer generation's lease.
        drop(receiver);

        let lease = registry
            .lease(&team, &agent)
            .expect("the newer generation's lease must remain");
        assert_eq!(
            lease.owner_generation, successor_generation,
            "an old generation's Drop-time unregister must be rejected (NotOwner) and swallowed, \
             never displacing a newer generation's lease"
        );
    }
}
