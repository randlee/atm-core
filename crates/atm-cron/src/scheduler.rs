use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;
use atm_core::boundary::{
    CronName, CronSchedule, CronScheduleStore, CronScheduler, CronStartSpec, CronTriggerResult,
    HookActionDispatcher, NewCronSchedule, PhaseId, TriggerDelay,
};
use atm_core::types::{HostName, TeamName};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};

#[cfg(feature = "test-utils")]
use crate::run_completion::{CronRunCompletionWaiter, RunCompletionTracker};
use crate::{Clock, CronEngineDeps, JitterSource, engine::CronEngine, expr, jitter, tick, worker};

pub struct AtmCronDeps {
    pub store: Arc<dyn CronScheduleStore>,
    pub dispatcher: Arc<dyn HookActionDispatcher>,
    pub clock: Arc<dyn Clock>,
    pub host: Option<HostName>,
    pub jitter: Arc<dyn JitterSource>,
}

pub struct AtmCron {
    pub(crate) deps: AtmCronDeps,
    pub(crate) typed_engine: CronEngine,
    reload: watch::Sender<u64>,
    triggers: mpsc::Sender<worker::TriggerRequest>,
    trigger_rx: tokio::sync::Mutex<Option<mpsc::Receiver<worker::TriggerRequest>>>,
    start_lock: tokio::sync::Mutex<()>,
    stopped: Arc<AtomicBool>,
    #[cfg(feature = "test-utils")]
    pub(crate) run_completions: Arc<RunCompletionTracker>,
}

impl AtmCron {
    pub fn new(deps: AtmCronDeps, engine_deps: CronEngineDeps) -> Self {
        let (triggers, trigger_rx) = mpsc::channel(64);
        Self {
            triggers,
            trigger_rx: tokio::sync::Mutex::new(Some(trigger_rx)),
            deps,
            typed_engine: CronEngine::new(engine_deps),
            reload: watch::channel(0).0,
            start_lock: tokio::sync::Mutex::new(()),
            stopped: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "test-utils")]
            run_completions: Arc::new(RunCompletionTracker::default()),
        }
    }

    fn check_running(&self) -> Result<(), sc_error::Error> {
        if self.stopped.load(Ordering::SeqCst) {
            // The worker is part of daemon serving state; after it exits only
            // daemon recovery can recreate it, so preserve the daemon code.
            Err(atm_error::atm_daemon_unavailable("cron worker stopped"))
        } else {
            Ok(())
        }
    }

    pub async fn start_worker(self: &Arc<Self>) -> Result<CronWorkerHandle, sc_error::Error> {
        let _lock = self.start_lock.lock().await;
        self.check_running()?;
        if self.reload.receiver_count() != 0 {
            // This method is daemon wiring and must run once. A duplicate
            // bootstrap is a daemon lifecycle invariant failure, not a
            // duplicate `atm cron start` request.
            return Err(atm_error::atm_daemon_lifecycle_wedge(
                "cron worker already started",
            ));
        }
        let reload = self.reload.subscribe();
        let rows = store_call(self.deps.store.clone(), |store| store.active_all()).await?;
        let triggers = self
            .trigger_rx
            .lock()
            .await
            .take()
            .ok_or_else(|| atm_error::atm_daemon_unavailable("cron worker already started"))?;
        let (shutdown, receiver) = oneshot::channel();
        let (running, settled) = watch::channel(0);
        let cron = self.clone();
        let guard = Stopped {
            stopped: self.stopped.clone(),
            #[cfg(feature = "test-utils")]
            run_completions: Arc::clone(&self.run_completions),
        };
        let worker = tokio::spawn(async move {
            let _guard = guard;
            worker::run(cron, rows, reload, triggers, receiver, running).await;
        });
        Ok(CronWorkerHandle {
            shutdown: Mutex::new(Some(shutdown)),
            worker: Mutex::new(Some(worker)),
            settled,
        })
    }

    fn bump(&self) {
        self.reload
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }
}

#[cfg(feature = "test-utils")]
pub trait AtmCronTestAccess {
    fn action_dispatcher(&self) -> &Arc<dyn HookActionDispatcher>;
    fn register_run_completion(&self, schedule: &CronSchedule) -> CronRunCompletionWaiter;
    fn original_runner_failure(&self, schedule: &CronSchedule) -> Option<sc_error::Error>;
}

#[cfg(feature = "test-utils")]
impl AtmCronTestAccess for AtmCron {
    fn action_dispatcher(&self) -> &Arc<dyn HookActionDispatcher> {
        &self.deps.dispatcher
    }

    fn register_run_completion(&self, schedule: &CronSchedule) -> CronRunCompletionWaiter {
        self.run_completions.register_next(schedule)
    }

    fn original_runner_failure(&self, schedule: &CronSchedule) -> Option<sc_error::Error> {
        self.typed_engine.runner_failure(schedule)
    }
}

struct Stopped {
    stopped: Arc<AtomicBool>,
    #[cfg(feature = "test-utils")]
    run_completions: Arc<RunCompletionTracker>,
}

impl Drop for Stopped {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        #[cfg(feature = "test-utils")]
        self.run_completions.close();
    }
}

pub(crate) async fn store_call<T: Send + 'static>(
    store: Arc<dyn CronScheduleStore>,
    operation: impl FnOnce(&dyn CronScheduleStore) -> Result<T, sc_error::Error> + Send + 'static,
) -> Result<T, sc_error::Error> {
    tokio::task::spawn_blocking(move || operation(store.as_ref()))
        .await
        .map_err(|source| {
            atm_error::atm_internal_error("cron store task failed").with_source(source)
        })?
}

impl atm_core::boundary::sealed::Sealed for AtmCron {}

#[async_trait]
impl CronScheduler for AtmCron {
    async fn trigger(
        &self,
        team: &TeamName,
        phase: &PhaseId,
        delay: TriggerDelay,
    ) -> Result<Vec<CronTriggerResult>, sc_error::Error> {
        self.check_running()?;
        if self.reload.receiver_count() == 0 {
            return Err(atm_error::atm_daemon_unavailable(
                "cron worker has not started",
            ));
        }
        let (reply, receiver) = oneshot::channel();
        self.triggers
            .send(worker::TriggerRequest {
                team: team.clone(),
                phase: phase.clone(),
                delay,
                reply,
            })
            .await
            .map_err(|_| atm_error::atm_daemon_unavailable("cron worker unavailable"))?;
        receiver
            .await
            .map_err(|_| atm_error::atm_daemon_unavailable("cron worker unavailable"))
    }

    async fn start(&self, spec: CronStartSpec) -> Result<CronSchedule, sc_error::Error> {
        self.check_running()?;
        let _lock = self.start_lock.lock().await;
        self.check_running()?;
        let now = self.deps.clock.now();
        let parsed = expr::parse(&spec.cron_expr, now)?;
        if tick::stop_due(&spec.stop, now) {
            return Err(atm_error::atm_cron_expr_invalid(
                "until is not in the future",
            ));
        }
        let rows = store_call(self.deps.store.clone(), |store| store.active_all()).await?;
        let held: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.cron_expr == spec.cron_expr
                    && !(row.team == spec.team
                        && row.phase == spec.phase
                        && row.name == spec.name.as_str())
            })
            .map(|row| row.jitter_s)
            .collect();
        let jitter_s = jitter::assign(&parsed, now, &held, self.deps.jitter.as_ref());
        let schedule = NewCronSchedule {
            team: spec.team,
            phase: spec.phase,
            name: spec.name.into(),
            cron_expr: spec.cron_expr,
            module_path: spec.module_path,
            cwd: spec.cwd,
            args: spec.args,
            timeout_ms: spec.timeout_ms,
            jitter_s,
            custom: spec.custom,
            stop: spec.stop,
            created_by: spec.created_by,
            created_at: now.into(),
        };
        let row = store_call(self.deps.store.clone(), move |store| store.start(schedule)).await?;
        self.bump();
        Ok(row)
    }

    async fn end(
        &self,
        team: &TeamName,
        phase: &PhaseId,
        name: Option<&CronName>,
    ) -> Result<Vec<CronSchedule>, sc_error::Error> {
        self.check_running()?;
        let (team, phase, name, now) = (
            team.clone(),
            phase.clone(),
            name.cloned(),
            self.deps.clock.now(),
        );
        let rows = store_call(self.deps.store.clone(), move |store| {
            store.end(
                &team,
                &phase,
                name.as_ref().map(CronName::as_str),
                now.into(),
            )
        })
        .await?;
        self.bump();
        Ok(rows)
    }

    async fn list(
        &self,
        team: Option<&TeamName>,
        phase: Option<&PhaseId>,
    ) -> Result<Vec<CronSchedule>, sc_error::Error> {
        self.check_running()?;
        let (team, phase) = (team.cloned(), phase.cloned());
        store_call(self.deps.store.clone(), move |store| {
            store.list(team.as_ref(), phase.as_ref())
        })
        .await
    }
}

pub struct CronWorkerHandle {
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    settled: watch::Receiver<usize>,
}

impl CronWorkerHandle {
    #[cfg(feature = "test-utils")]
    #[doc(hidden)]
    pub fn with_settled_for_test(settled: watch::Receiver<usize>) -> Self {
        Self {
            shutdown: Mutex::new(None),
            worker: Mutex::new(None),
            settled,
        }
    }

    /// Stops the worker within the supplied daemon shutdown deadline.
    pub async fn shutdown(&self, deadline: tokio::time::Instant) {
        if let Some(sender) = self
            .shutdown
            .lock()
            .expect("cron shutdown lock poisoned")
            .take()
        {
            let _ = sender.send(());
        }
        let worker = self
            .worker
            .lock()
            .expect("cron worker lock poisoned")
            .take();
        let mut deadline_expired = false;
        if let Some(mut worker) = worker
            && tokio::time::timeout_at(deadline, &mut worker)
                .await
                .is_err()
        {
            deadline_expired = true;
            let running = *self.settled.borrow();
            tracing::error!(
                subsystem = "atm_cron",
                action = "shutdown_deadline",
                outcome = "failed",
                running,
                "cron shutdown deadline passed with {running} run(s) still in flight"
            );
            worker.abort();
            let _ = worker.await;
        }
        let mut settled = self.settled.clone();
        if !deadline_expired
            && tokio::time::timeout_at(deadline, settled.wait_for(|running| *running == 0))
                .await
                .is_err()
        {
            let running = *self.settled.borrow();
            tracing::error!(
                subsystem = "atm_cron",
                action = "shutdown_deadline",
                outcome = "failed",
                running,
                "cron shutdown deadline passed with {running} run(s) still in flight"
            );
        }
    }
}

impl Drop for CronWorkerHandle {
    fn drop(&mut self) {
        if let Some(sender) = self
            .shutdown
            .get_mut()
            .expect("cron shutdown lock poisoned")
            .take()
        {
            let _ = sender.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        sync::{Arc, Mutex},
        task::{Context, Poll, Waker},
        time::Duration,
    };

    use atm_core::boundary::CronScheduleStore;
    use atm_runtime_test_support::InMemoryCronScheduleStore;
    use tokio::sync::watch;

    use super::{CronWorkerHandle, store_call};

    #[tokio::test(start_paused = true)]
    async fn shutdown_waits_for_in_flight_runs_after_worker_join() {
        let (running, settled) = watch::channel(1);
        let worker = CronWorkerHandle {
            shutdown: Mutex::new(None),
            worker: Mutex::new(None),
            settled,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut shutdown = Box::pin(worker.shutdown(deadline));
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);

        assert!(matches!(
            shutdown.as_mut().poll(&mut context),
            Poll::Pending
        ));
        running.send_replace(0);
        shutdown.await;
    }

    #[tokio::test]
    async fn store_task_join_error_keeps_its_source_and_specific_code() {
        let store: Arc<dyn CronScheduleStore> = Arc::new(InMemoryCronScheduleStore::new());
        let error = store_call(store, |_store| -> Result<(), sc_error::Error> {
            panic!("injected cron store task panic")
        })
        .await
        .expect_err("panicking store task must fail");

        assert_eq!(error.code(), atm_error::ATM_INTERNAL_ERROR);
        assert!(
            std::error::Error::source(&error)
                .expect("JoinError source is retained")
                .to_string()
                .contains("injected cron store task panic")
        );
    }
}
