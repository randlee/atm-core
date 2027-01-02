//! BD6 cumulative shutdown deadline over a composed daemon with stalled
//! steps.
//!
//! Every step that can stall without changing a production API stalls: a
//! local write held open by its received hook (listener drain), a recovery
//! sweep and transition drain that never finish, a peer write whose detached
//! hook never finishes (peer-connection drain), a task telemetry sink held
//! until the test ends, a `$ATM_TEMP` sweep pass blocked in its
//! observability emit, an OTLP export to a collector that never answers
//! (exporter shutdown), and a retained-logger flush held on the blocking
//! pool (both logger flush steps). The test pauses Tokio time before the held
//! request starts and advances it explicitly through the request and shutdown
//! deadlines; a blocking guard prevents implicit clock advancement.
#![cfg(test)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use atm_core::AuthenticatedIngress;
use atm_core::SweepConfig;
use atm_core::api::{ApiRequest, RequestDeadline};
use atm_core::boundary::{
    AsyncMessageReceivedHookEmitter, BuiltInPostSendDispatch, MessageReceivedHookSelector,
    PostSendEmissionPath,
};

use atm_core::observability::{
    AtmLogQuery, AtmLogSnapshot, AtmObservabilityHealth, CommandEvent, LogTailSession,
    NullObservability, ObservabilityPort,
};
use atm_core::protocol::RequestEnvelope;
use atm_http_runtime::{CanonicalWriteHandler, RuntimeHealth};
use atm_runtime::TaskTelemetryRuntime;
use atm_runtime_test_support::{StallRelease, StalledTaskTelemetrySink};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;

use super::{
    Daemon, EXPORT_WAIT, Receiver, assert_shutdown_deadline_passed_through, endpoint_env,
    task_record,
};
use crate::DaemonLaunchIdentity;
use crate::atm_temp_sweeper_runtime::AtmTempSweeperRuntime;
use crate::daemon_observability::RETAINED_LOG_WRITER_SHUTDOWN_TIMEOUT;
use crate::queue_drain::RecoverySweepHandle;
use crate::shutdown_probe::{Probe, observe};

/// Reports each hook start, then never finishes.
struct StallingHook(UnboundedSender<()>);

impl atm_core::boundary::sealed::Sealed for StallingHook {}

impl AsyncMessageReceivedHookEmitter for StallingHook {
    fn emit_received_message(
        &self,
        _dispatch: BuiltInPostSendDispatch,
        _deadline: RequestDeadline,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>,
    > {
        let _ = self.0.send(());
        Box::pin(std::future::pending())
    }
}

struct StallingSelector(StallingHook);

impl atm_core::boundary::sealed::Sealed for StallingSelector {}

impl MessageReceivedHookSelector for StallingSelector {
    fn select_emitter(
        &self,
        _dispatch: &BuiltInPostSendDispatch,
    ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
        Some(&self.0)
    }
}

/// A telemetry sink that reports each emit on `entered`, then holds it until
/// the returned release is dropped.
fn reporting_stalled_sink(
    entered: UnboundedSender<()>,
) -> (StalledTaskTelemetrySink, StallRelease) {
    StalledTaskTelemetrySink::reporting(move || {
        let _ = entered.send(());
    })
}

/// Blocks the calling thread until the paired [`Release`] is dropped.
type Blocked = Arc<Mutex<std::sync::mpsc::Receiver<()>>>;

fn block_until_released(blocked: &Blocked) {
    let _ = crate::shutdown_probe::bounded_recv(
        &blocked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        "sweeper or logger release",
    );
}

/// An observability port whose `emit` reports entry, then blocks its thread
/// until the paired [`Release`] is dropped.
struct BlockingEmit {
    entered: UnboundedSender<()>,
    release: Blocked,
}

/// Unblocks every blocked thread when dropped, so the test runtime's
/// shutdown can join the blocked sweep and flush threads.
struct Release {
    _sender: std::sync::mpsc::Sender<()>,
}

impl atm_core::boundary::sealed::Sealed for BlockingEmit {}

impl ObservabilityPort for BlockingEmit {
    fn emit(&self, _event: CommandEvent) -> Result<(), sc_error::Error> {
        let _ = self.entered.send(());
        block_until_released(&self.release);
        Ok(())
    }

    fn query(&self, req: AtmLogQuery) -> Result<AtmLogSnapshot, sc_error::Error> {
        NullObservability.query(req)
    }

    fn follow(&self, req: AtmLogQuery) -> Result<LogTailSession, sc_error::Error> {
        NullObservability.follow(req)
    }

    fn health(&self) -> Result<AtmObservabilityHealth, sc_error::Error> {
        NullObservability.health()
    }
}

async fn hook_started(started: &mut UnboundedReceiver<()>, what: &str) {
    tokio::time::timeout(Duration::from_secs(10), started.recv())
        .await
        .unwrap_or_else(|_| panic!("{what} hook never started"))
        .expect("stalling hook is alive");
}

/// Positive: with every stallable step stalled, the production shutdown
/// sequence gives every step the one deadline fixed at entry, and the logger
/// and exporter waits compute no later one. The forever-stalled recovery
/// sweep ends through that deadline, so every later step starts past it and
/// neither logger flush is attempted.
/// Negative: no elapsed time is compared; the recorded deadlines prove the
/// bound by construction.
#[tokio::test]
async fn every_stalled_shutdown_step_shares_one_cumulative_deadline() {
    let stalled = Receiver::start(true).await;
    let (root, observability) = Daemon::bootstrap(endpoint_env(&stalled.endpoint)).await;
    let (started_tx, mut started) = unbounded_channel();
    let selector: Arc<dyn MessageReceivedHookSelector> =
        Arc::new(StallingSelector(StallingHook(started_tx)));
    let mut daemon = Daemon::compose_with_selector(root, observability, None, selector).await;

    let (clock_release, clock_guard) = std::sync::mpsc::channel::<()>();
    let (guard_started, guard_ready) = tokio::sync::oneshot::channel();
    let guard = tokio::task::spawn_blocking(move || {
        let _ = guard_started.send(());
        crate::shutdown_probe::bounded_recv(&clock_guard, "shutdown clock release")
    });
    guard_ready.await.expect("clock guard started");
    tokio::time::pause();

    for seq in 1..=64 {
        daemon.workers.task_telemetry.try_emit(task_record(seq));
    }
    daemon.observability.start_test_export();
    stalled
        .capture
        .wait(EXPORT_WAIT, "a stalled export", || {
            stalled
                .capture
                .started
                .load(std::sync::atomic::Ordering::SeqCst)
                >= 1
        })
        .await;
    daemon
        .handler
        .dispatch_with_request_id(
            ApiRequest::new(RequestEnvelope::Write(Box::new(daemon.request(
                "sender",
                "recipient",
                "BD6-F1-PEER",
                None,
            )))),
            AuthenticatedIngress::Peer,
            RequestDeadline::after(Duration::from_secs(10)),
            atm_core::protocol::next_request_id(),
        )
        .await
        .expect("a peer write is acknowledged before its detached hook");
    hook_started(&mut started, "detached peer").await;

    // Recovery sweep: the sweep and one transition drain never finish. The
    // composed handle it replaces aborts on drop.
    daemon.workers.recovery_sweep = RecoverySweepHandle::stalled_for_test(RuntimeHealth::default());

    // Task telemetry drain: one record sits in a sink held until the test
    // ends; the earlier stalled steps have used the whole shared deadline, so it
    // is the deadline, not the 2 s drain, that ends this one. The composed runtime it
    // replaces stops at once.
    let (sink_tx, mut sink_entered) = unbounded_channel();
    let (sink, _sink_release) = reporting_stalled_sink(sink_tx);
    let (runtime_tx, runtime_rx) = tokio::sync::oneshot::channel();
    let (runtime_stop, runtime_stopped) = std::sync::mpsc::channel::<()>();
    let telemetry_thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("telemetry runtime");
        let _entered = runtime.enter();
        let _ = runtime_tx.send((
            TaskTelemetryRuntime::start(Arc::new(sink)),
            runtime.handle().clone(),
        ));
        let _ = crate::shutdown_probe::bounded_recv(&runtime_stopped, "telemetry runtime stop");
    });
    let (task_telemetry, background_runtime) = runtime_rx.await.expect("telemetry runtime started");
    task_telemetry.try_emit(task_record(65));
    hook_started(&mut sink_entered, "task telemetry sink").await;
    std::mem::replace(&mut daemon.workers.task_telemetry, task_telemetry)
        .shutdown(Instant::now())
        .await;

    // Temp sweeper: its first pass blocks in the observability emit, which
    // it makes only with a launch team and identity.
    let (entered, mut emit_entered) = unbounded_channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let _release = Release { _sender: release };
    let blocked: Blocked = Arc::new(Mutex::new(blocked));
    let sweep_root = daemon.root.path().join("atm-temp-stalled");
    std::fs::create_dir_all(&sweep_root).expect("sweep root");
    daemon.workers.atm_temp_sweeper = {
        let _entered = background_runtime.enter();
        AtmTempSweeperRuntime::start(
            sweep_root,
            SweepConfig {
                interval: Duration::from_secs(3600),
                ttl: Duration::from_secs(3600),
            },
            Arc::new(BlockingEmit {
                entered,
                release: Arc::clone(&blocked),
            }),
            DaemonLaunchIdentity {
                team: Some(super::TEAM.parse().expect("team")),
                identity: Some("atm-daemon".parse().expect("identity")),
            },
        )
    };
    hook_started(&mut emit_entered, "temp sweep emit").await;

    // Retained logger: every flush blocks until released. Earlier steps use
    // the whole deadline, so a flush that honours it is never attempted.
    let probe = Probe::new();
    probe.stall_logger_flush(move || block_until_released(&blocked));

    let client = Arc::clone(&daemon.client);
    let request = daemon.request("sender", "recipient", "BD6-F1-LOCAL", None);
    let in_flight = tokio::spawn(async move {
        client
            .execute(ApiRequest::new(RequestEnvelope::Write(Box::new(request))))
            .await
    });
    hook_started(&mut started, "in-flight local").await;

    let observed_probe = Arc::clone(&probe);
    let stopping = tokio::spawn(async move { observe(&observed_probe, daemon.shutdown()).await });
    tokio::time::timeout(
        atm_core::test_support::HANG_GUARD,
        probe.wait_for_start("listener"),
    )
    .await
    .expect("listener started");
    tokio::time::timeout(
        atm_core::test_support::HANG_GUARD,
        probe.wait_for_start("recovery_sweep"),
    )
    .await
    .expect("recovery started");
    let hook_budget = atm_storage::request_budget::SERVER_REQUEST_BUDGET
        - atm_storage::request_budget::RESPONSE_HANDOFF_GRACE;
    tokio::time::advance(hook_budget).await;
    tokio::time::timeout(
        atm_core::test_support::HANG_GUARD,
        probe.wait_for_completion("listener"),
    )
    .await
    .expect("listener completed");
    // Keep time fixed until the client receives the listener's response.
    let held_request = in_flight.await.expect("held request client task joins");
    tokio::time::advance(super::super::REPLACEMENT_DRAIN_DEADLINE - hook_budget).await;
    clock_release.send(()).expect("release clock guard");
    guard
        .await
        .expect("clock guard joined")
        .expect("clock guard held until release");
    let stopped = stopping.await.expect("shutdown task joined");

    let steps = probe.steps();
    // The one exemption from `assert_one_shutdown_deadline`: the stalled
    // recovery sweep is ended by the shared deadline itself, so it returns
    // after it by the timer's wake latency, asserted below.
    let deadline = assert_shutdown_deadline_passed_through(&steps);
    let sweep = steps
        .iter()
        .find(|step| step.step == "recovery_sweep")
        .expect("recovery sweep step");
    assert!(sweep.returned >= deadline, "{steps:#?}");
    assert_eq!(
        steps
            .iter()
            .filter(|step| step.step.starts_with("logger.flush"))
            .map(|step| step.step)
            .collect::<Vec<_>>(),
        ["logger.flush.skipped", "logger.flush.skipped"],
        "{steps:#?}"
    );
    // The held request ends at its own server budget, inside the drain; the
    // detached hook then gets only what the listener left.
    stopped.expect("the listener drained the held request within its budget");
    held_request.expect("the held local write completes once the drain releases it");
    stalled.abort().await;
    drop(_sink_release);
    drop(_release);
    drop(runtime_stop);
    telemetry_thread.join().expect("telemetry runtime stopped");
}

/// Positive: a stalled retained-logger flush waits until the caller's
/// deadline when that comes first, and otherwise until the 1s logger bound
/// from its start: the recorded wait bound is exactly the earlier of the two
/// and the flush returns no earlier than it.
/// Negative: the clock is paused and only this test advances it, after the
/// stalled flush has started, so no deadline can pass before `flush_logger`
/// runs and no elapsed time is compared.
#[tokio::test(start_paused = true)]
async fn a_stalled_logger_flush_ends_at_the_earlier_of_deadline_and_bound() {
    let (_root, observability) =
        Daemon::bootstrap(atm_core::test_support::FakeEnvSource::new([])).await;
    let (entered, mut flush_entered) = unbounded_channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let _release = Release { _sender: release };
    let blocked: Blocked = Arc::new(Mutex::new(blocked));
    let probe = Probe::new();
    probe.stall_logger_flush(move || {
        let _ = entered.send(());
        block_until_released(&blocked);
    });

    // A held blocking flush stops the paused clock advancing on its own; each
    // wait ends only when the test advances past its bound.
    let early_by = Duration::from_millis(300);
    let early = Instant::now() + early_by;
    tokio::join!(observe(&probe, observability.flush_logger(early)), async {
        hook_started(&mut flush_entered, "first logger flush").await;
        tokio::time::advance(early_by).await;
    });
    let late = Instant::now() + Duration::from_secs(5);
    tokio::join!(observe(&probe, observability.flush_logger(late)), async {
        hook_started(&mut flush_entered, "second logger flush").await;
        tokio::time::advance(RETAINED_LOG_WRITER_SHUTDOWN_TIMEOUT).await;
    });

    let steps = probe.steps();
    let [first, second] = steps.as_slice() else {
        panic!("two logger flushes: {steps:#?}");
    };
    for (step, deadline) in [(first, early), (second, late)] {
        assert_eq!(step.step, "logger.flush", "{steps:#?}");
        assert_eq!(
            step.deadline,
            deadline.min(step.started + RETAINED_LOG_WRITER_SHUTDOWN_TIMEOUT),
            "{steps:#?}"
        );
        assert!(step.returned >= step.deadline, "{steps:#?}");
    }
    assert_eq!(first.deadline, early, "{steps:#?}");
    assert_eq!(
        second.deadline,
        second.started + RETAINED_LOG_WRITER_SHUTDOWN_TIMEOUT,
        "{steps:#?}"
    );
}
