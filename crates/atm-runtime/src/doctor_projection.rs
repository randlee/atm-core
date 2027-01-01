//! Bounded Tokio projection for the daemon's control-plane doctor request.
//!
//! The HTTP adapter submits one typed request to this port.  Four independent
//! workers execute the retained core projection; callers wait only until their
//! request deadline and excess callers are rejected explicitly rather than
//! serialized behind the mailbox read bridge.

use std::sync::Arc;

use atm_core::LocalServiceRuntime;
use atm_core::api::RequestDeadline;
use atm_core::doctor::{
    DoctorExecutionContext, DoctorFinding, DoctorQuery, DoctorReport, DoctorSeverity,
    DoctorTeamScope, HerdrEndpointDoctor, ReaderPoolDoctorReport, RuntimeDoctorPorts,
    append_doctor_findings, presence_findings_for_team, run_doctor_with_runtime_ports,
};
use atm_core::herdr_configured::herdr_is_configured;
use atm_core::observability::ObservabilityPort;
use atm_core::protocol::RuntimeStatusSnapshot;

use crate::{StateHandoffDiagnostics, SupervisorState};

/// Fixed bounded-control-plane settings for the doctor projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoctorProjectionConfig {
    pub worker_count: usize,
    pub queue_depth: usize,
    /// Effective capacities selected by the live storage assembly. The field
    /// remains absent for projections not attached to a running daemon.
    pub reader_lanes: Option<ReaderPoolDoctorReport>,
}

impl Default for DoctorProjectionConfig {
    fn default() -> Self {
        Self {
            worker_count: 4,
            queue_depth: 16,
            reader_lanes: None,
        }
    }
}

/// In-process daemon details supplied by the HTTP composition layer.
#[derive(Debug, Clone, Default)]
pub struct DoctorProjectionContext {
    pub runtime_status: Option<RuntimeStatusSnapshot>,
    pub daemon_context: Option<DoctorExecutionContext>,
    pub handoff: Option<StateHandoffDiagnostics>,
}

#[async_trait::async_trait]
pub trait DoctorProjection: Send + Sync {
    async fn project(
        &self,
        query: DoctorQuery,
        context: DoctorProjectionContext,
        deadline: RequestDeadline,
    ) -> Result<DoctorReport, sc_error::Error>;
}

/// Composition-owned bounded control lane.  Worker tasks are aborted when
/// the final projection clone drops, so test and daemon shutdown do not retain
/// a storage assembly through an orphaned background task.
#[derive(Clone)]
pub struct StorageDoctorProjection {
    sender: tokio::sync::mpsc::Sender<DoctorJob>,
    runtime: LocalServiceRuntime,
    endpoint_doctor: Arc<dyn HerdrEndpointDoctor>,
    reader_lanes: Option<ReaderPoolDoctorReport>,
    workers: Arc<DoctorWorkers>,
    #[cfg(test)]
    frozen_clock: Option<(RequestDeadline, std::time::Duration)>,
}

struct DoctorWorkers {
    handles: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for DoctorWorkers {
    fn drop(&mut self) {
        for handle in &self.handles {
            handle.abort();
        }
    }
}

struct DoctorJob {
    query: DoctorQuery,
    response: tokio::sync::oneshot::Sender<Result<DoctorReport, sc_error::Error>>,
}

impl StorageDoctorProjection {
    pub fn start(
        config: DoctorProjectionConfig,
        runtime: LocalServiceRuntime,
        doctor_ports: RuntimeDoctorPorts,
        observability: Arc<dyn ObservabilityPort + Send + Sync>,
    ) -> Result<Self, sc_error::Error> {
        if config.worker_count == 0 || config.queue_depth == 0 {
            return Err(atm_error::atm_message_validation_failed(
                "doctor projection worker count and queue depth must be non-zero",
            ).with_hint(
                "configure at least one doctor worker and one queue slot, then restart the runtime.",
            ));
        }
        tokio::runtime::Handle::try_current().map_err(|_| {
            atm_error::atm_daemon_unavailable(
                "doctor projection must start inside the Tokio runtime",
            )
            .with_hint("start the HTTP runtime under Tokio and retry the doctor request.")
        })?;
        let (sender, receiver) = tokio::sync::mpsc::channel(config.queue_depth);
        let endpoint_doctor = Arc::clone(&doctor_ports.herdr_endpoint);
        let reader_lanes = config.reader_lanes;
        let receiver = Arc::new(tokio::sync::Mutex::new(receiver));
        let mut handles = Vec::with_capacity(config.worker_count);
        for _ in 0..config.worker_count {
            let receiver = Arc::clone(&receiver);
            let runtime = runtime.clone();
            let doctor_ports = doctor_ports.clone();
            let observability = Arc::clone(&observability);
            handles.push(tokio::spawn(async move {
                run_doctor_worker(receiver, runtime, doctor_ports, observability).await;
            }));
        }
        Ok(Self {
            sender,
            runtime,
            endpoint_doctor,
            reader_lanes,
            workers: Arc::new(DoctorWorkers { handles }),
            #[cfg(test)]
            frozen_clock: None,
        })
    }
}

#[async_trait::async_trait]
impl DoctorProjection for StorageDoctorProjection {
    async fn project(
        &self,
        query: DoctorQuery,
        context: DoctorProjectionContext,
        deadline: RequestDeadline,
    ) -> Result<DoctorReport, sc_error::Error> {
        #[cfg(test)]
        let remaining = self.test_remaining(deadline);
        #[cfg(not(test))]
        let remaining = deadline.remaining();
        let remaining = remaining.ok_or_else(|| {
            atm_error::atm_daemon_unavailable(
                "doctor request deadline expired before control-lane admission",
            )
            .with_hint("increase the request deadline or retry when the daemon is ready.")
        })?;
        let (response, response_receiver) = tokio::sync::oneshot::channel();
        self.sender
            .try_send(DoctorJob { query, response })
            .map_err(|error| match error {
                tokio::sync::mpsc::error::TrySendError::Full(_) => {
                    atm_error::atm_daemon_connection_saturated("doctor control lane is saturated")
                        .with_hint("wait for an in-flight doctor request to finish, then retry.")
                }
                tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                    atm_error::atm_daemon_unavailable("doctor control lane is unavailable")
                        .with_hint("restart the HTTP runtime and retry the doctor request.")
                }
            })?;
        #[cfg(test)]
        let response = self.test_response(remaining, response_receiver).await;
        #[cfg(not(test))]
        let response = tokio::time::timeout(remaining, response_receiver).await;
        let mut report = response
            .map_err(|_| {
                atm_error::atm_daemon_unavailable("doctor request deadline expired")
                    .with_hint("increase the request deadline or retry when the daemon is ready.")
            })?
            .map_err(|_| {
                atm_error::atm_daemon_unavailable("doctor control lane stopped")
                    .with_hint("restart the HTTP runtime and retry the doctor request.")
            })??;
        let rosters = report
            .member_roster
            .clone()
            .into_iter()
            .chain(report.team_rosters.clone())
            .collect::<Vec<_>>();
        if rosters.is_empty() {
            // Without a resolved team there is no Herdr-backed member to
            // inspect. This is a known, unconfigured state rather than a
            // guessed endpoint result.
            report.herdr.configured = Some(false);
        } else {
            let per_team_budget = deadline
                .remaining()
                .map(|remaining| remaining / rosters.len() as u32);
            let scope = report.resolved_team_scope.clone();
            for roster in rosters {
                if deadline.expired() {
                    append_deadline_finding(
                        &mut report,
                        "doctor request deadline expired before the next Herdr team projection",
                    );
                    break;
                }
                self.append_herdr_report(&mut report, &roster, &scope, deadline, per_team_budget)
                    .await;
            }
        }
        append_context_findings(&mut report, context);
        report.reader_lanes = self.reader_lanes;
        Ok(report)
    }
}

impl StorageDoctorProjection {
    #[cfg(test)]
    fn test_remaining(&self, deadline: RequestDeadline) -> Option<std::time::Duration> {
        match self.frozen_clock {
            Some((expected, remaining)) => {
                assert_eq!(deadline, expected);
                (!remaining.is_zero()).then_some(remaining)
            }
            None => deadline.remaining(),
        }
    }

    #[cfg(test)]
    async fn test_response(
        &self,
        remaining: std::time::Duration,
        receiver: tokio::sync::oneshot::Receiver<Result<DoctorReport, sc_error::Error>>,
    ) -> Result<
        Result<Result<DoctorReport, sc_error::Error>, tokio::sync::oneshot::error::RecvError>,
        tokio::time::error::Elapsed,
    > {
        if self.frozen_clock.is_some() {
            // A frozen clock cannot reach the deadline; only the worker can complete.
            Ok(receiver.await)
        } else {
            tokio::time::timeout(remaining, receiver).await
        }
    }

    async fn append_herdr_report(
        &self,
        report: &mut DoctorReport,
        roster: &atm_core::team_admin::MembersList,
        scope: &DoctorTeamScope,
        caller_deadline: RequestDeadline,
        budget: Option<std::time::Duration>,
    ) {
        let configured = herdr_is_configured(roster);
        report.herdr.configured = Some(report.herdr.configured.unwrap_or(false) || configured);
        let Some(remaining) = caller_deadline.remaining() else {
            append_deadline_finding(
                report,
                "doctor request deadline expired before Herdr projection",
            );
            return;
        };
        let timeout_budget = budget.map_or(remaining, |budget| budget.min(remaining));
        match tokio::time::timeout(
            timeout_budget,
            self.endpoint_doctor.observe(roster, caller_deadline),
        )
        .await
        {
            Ok(observations) => {
                let mut findings = presence_findings_for_team(
                    &observations,
                    scope.is_all_teams().then_some(&roster.team),
                );
                let runtime = self.runtime.roster_runtime_observations(&roster.team);
                for presence in observations.iter().flat_map(|endpoint| &endpoint.members) {
                    if let Some((_, record)) =
                        runtime.iter().find(|(member, _)| *member == presence.name)
                    {
                        for difference in presence.disagreements(
                            record.state,
                            record.herdr_status,
                            &record.harness_sessions.sessions,
                        ) {
                            findings.push(DoctorFinding {
                                severity: DoctorSeverity::Warning,
                                code: atm_error::ATM_WARNING_HERDR_MISMATCH,
                                message: format!("{}@{} {difference}", presence.name, roster.team),
                                remediation: Some("Inspect the ATM and Herdr observations; delivery remains available.".to_owned()),
                            });
                        }
                    }
                }
                report
                    .herdr
                    .endpoints
                    .extend(observations.into_iter().map(Into::into));
                append_doctor_findings(report, findings);
            }
            Err(_) => {
                let finding = herdr_deadline_finding();
                report.herdr.error = Some(finding.clone());
                append_doctor_findings(report, vec![finding]);
            }
        }
    }
}

fn herdr_deadline_finding() -> DoctorFinding {
    DoctorFinding {
        severity: DoctorSeverity::Warning,
        code: atm_error::ATM_DAEMON_UNAVAILABLE,
        message: "Herdr presence projection exceeded its per-team doctor budget".to_owned(),
        remediation: Some("Inspect the Herdr service, then rerun `atm doctor`.".to_owned()),
    }
}

fn append_deadline_finding(report: &mut DoctorReport, message: &str) {
    let finding = DoctorFinding {
        severity: DoctorSeverity::Warning,
        code: atm_error::ATM_DAEMON_UNAVAILABLE,
        message: message.to_owned(),
        remediation: Some(
            "Increase the doctor request deadline, then rerun `atm doctor`.".to_owned(),
        ),
    };
    report.herdr.error = Some(finding.clone());
    append_doctor_findings(report, vec![finding]);
}

fn append_context_findings(report: &mut DoctorReport, context: DoctorProjectionContext) {
    if let Some(runtime_status) = context.runtime_status {
        report.runtime_status = Some(runtime_status.clone());
        append_doctor_findings(
            report,
            atm_core::doctor::runtime_condition_findings(&runtime_status),
        );
    }
    if let Some(handoff) = context.handoff
        && handoff.state != SupervisorState::Ready
    {
        append_doctor_findings(
            report,
            vec![DoctorFinding {
                severity: DoctorSeverity::Warning,
                code: atm_error::ATM_DAEMON_UNAVAILABLE,
                message: format!(
                    "mailbox read-state handoff is {:?}; buffered={}, restarts={}, rejected_full={}, rejected_unavailable={}, retry_deadline_exhaustions={}",
                    handoff.state,
                    handoff.buffered_depth,
                    handoff.restart_count,
                    handoff.rejected_buffer_full,
                    handoff.rejected_unavailable,
                    handoff.retry_deadline_exhaustions,
                ),
                remediation: Some(
                    "Inspect the mailbox writer lane and restart the daemon if the handoff does not recover."
                        .to_owned(),
                ),
            }],
        );
    }
    report.daemon_context = context.daemon_context;
}

impl StorageDoctorProjection {
    /// True only after the bounded worker set has fully stopped.
    #[must_use]
    pub fn workers_finished(&self) -> bool {
        self.workers
            .handles
            .iter()
            .all(tokio::task::JoinHandle::is_finished)
    }
}

async fn run_doctor_worker(
    receiver: Arc<tokio::sync::Mutex<tokio::sync::mpsc::Receiver<DoctorJob>>>,
    runtime: LocalServiceRuntime,
    doctor_ports: RuntimeDoctorPorts,
    observability: Arc<dyn ObservabilityPort + Send + Sync>,
) {
    loop {
        let Some(job) = receiver.lock().await.recv().await else {
            return;
        };
        let runtime = runtime.clone();
        let doctor_ports = doctor_ports.clone();
        let observability = Arc::clone(&observability);
        let result = tokio::task::spawn_blocking(move || {
            run_doctor_with_runtime_ports(
                job.query,
                observability.as_ref(),
                &runtime,
                &doctor_ports,
                None,
            )
        })
        .await
        .map_err(|error| {
            atm_error::atm_daemon_unavailable(format!("doctor worker failed: {error}"))
                .with_hint("restart the HTTP runtime and retry the doctor request.")
        });
        let _ = job.response.send(result.and_then(|report| report));
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use atm_core::api::RequestDeadline;
    use atm_core::doctor::{DoctorQuery, HerdrEndpointDoctor, RuntimeDoctorPorts};
    use atm_core::observability::NullObservability;
    use atm_core::team_admin::MembersList;
    use atm_core::types::{AgentName, TeamName};
    use atm_runtime_test_support::open_isolated_sqlite_boundary;
    use atm_storage::{RosterHarness, RosterMember, RosterMemberKind, RosterSnapshot};

    use super::{
        DoctorProjection, DoctorProjectionConfig, DoctorProjectionContext, StorageDoctorProjection,
    };

    #[derive(Clone)]
    struct CountingEndpoint {
        calls: Arc<AtomicUsize>,
    }

    impl atm_core::boundary::sealed::Sealed for CountingEndpoint {}

    impl HerdrEndpointDoctor for CountingEndpoint {
        fn observe<'a>(
            &'a self,
            _roster: &'a MembersList,
            _caller_deadline: RequestDeadline,
        ) -> Pin<
            Box<dyn Future<Output = Vec<atm_core::doctor::HerdrEndpointObservation>> + Send + 'a>,
        > {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Vec::new() })
        }
    }

    fn roster(team: &str) -> RosterSnapshot {
        let team = TeamName::from_validated(team);
        let member = AgentName::from_validated(format!("{team}-member"));
        RosterSnapshot {
            team_name: team.clone(),
            members: vec![RosterMember {
                harness_session: None,
                team_name: team,
                agent_name: member,
                member_kind: RosterMemberKind::Permanent,
                harness: RosterHarness::ClaudeCode,
                agent_type: atm_storage::AgentType::Worker,
                model: Default::default(),
                recipient_pane_id: None,
                metadata_json: serde_json::Map::new(),
            }],
            refreshed_at: None,
        }
    }

    #[derive(Debug)]
    enum GateEntryFailure {
        GateClosed,
        RequestFailed(sc_error::Code),
        RequestPanicked(String),
        RequestCompletedBeforeEntry,
    }

    async fn wait_for_doctor_entry(
        entered: tokio::sync::oneshot::Receiver<()>,
        request: &mut tokio::task::JoinHandle<
            Result<atm_core::doctor::DoctorReport, sc_error::Error>,
        >,
    ) -> Result<(), GateEntryFailure> {
        tokio::select! {
            entry = entered => entry.map_err(|_| GateEntryFailure::GateClosed),
            result = request => Err(match result {
                Ok(Err(error)) => GateEntryFailure::RequestFailed(error.code()),
                Err(error) => GateEntryFailure::RequestPanicked(error.to_string()),
                Ok(Ok(_)) => GateEntryFailure::RequestCompletedBeforeEntry,
            }),
        }
    }

    #[tokio::test]
    async fn doctor_projection_rejects_control_lane_overload_explicitly() {
        let root = std::env::temp_dir().join(format!(
            "atm-runtime-doctor-overload-{}",
            atm_storage::AtmMessageId::new()
        ));
        std::fs::create_dir_all(&root).expect("temporary runtime root");
        let assembly = open_isolated_sqlite_boundary(&root).expect("runtime assembly");
        let mut ports = assembly.doctor_ports.clone();
        let (gated, entered, release) =
            atm_runtime_test_support::GatedConfigDoctor::new(ports.config_doctor);
        ports.config_doctor = Arc::new(gated);
        // Already expired against wall time, but still live on the frozen clock.
        let now = std::time::Instant::now() - std::time::Duration::from_secs(2);
        let deadline = RequestDeadline::after_at(now, std::time::Duration::from_secs(1));
        let mut projection = StorageDoctorProjection::start(
            DoctorProjectionConfig {
                worker_count: 1,
                queue_depth: 1,
                ..DoctorProjectionConfig::default()
            },
            assembly.service_runtime.clone(),
            ports,
            Arc::new(NullObservability),
        )
        .expect("start bounded doctor projection");
        projection.frozen_clock = Some((deadline, std::time::Duration::from_secs(1)));
        let projection = Arc::new(projection);
        let query = DoctorQuery {
            home_dir: root.clone(),
            current_dir: root.clone(),
            ..DoctorQuery::default()
        };
        let held_projection = Arc::clone(&projection);
        let held_query = query.clone();
        let mut held = tokio::spawn(async move {
            held_projection
                .project(held_query, DoctorProjectionContext::default(), deadline)
                .await
        });
        wait_for_doctor_entry(entered, &mut held)
            .await
            .expect("doctor worker reaches the gate");

        // A pending poll submits the request into the sole slot while the worker is held.
        let mut queued = Box::pin(projection.project(
            query.clone(),
            DoctorProjectionContext::default(),
            deadline,
        ));
        let queued_poll = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(queued.as_mut(), cx))
        })
        .await;
        assert!(
            queued_poll.is_pending(),
            "second request waits in the queue"
        );
        let error = projection
            .project(query, DoctorProjectionContext::default(), deadline)
            .await
            .expect_err("full queue rejects the third request");
        assert_eq!(
            error.fields().code,
            atm_error::ATM_DAEMON_CONNECTION_SATURATED
        );

        release.send(()).expect("release doctor worker");
        held.await
            .expect("held request joins")
            .expect("held request completes");
        queued.await.expect("queued request completes");
    }

    #[tokio::test]
    async fn doctor_gate_reports_worker_exit_before_entry() {
        let root = std::env::temp_dir().join(format!(
            "atm-runtime-doctor-worker-exit-{}",
            atm_storage::AtmMessageId::new()
        ));
        std::fs::create_dir_all(&root).expect("temporary runtime root");
        let assembly = open_isolated_sqlite_boundary(&root).expect("runtime assembly");
        let mut ports = assembly.doctor_ports.clone();
        let (gated, entered, _release) =
            atm_runtime_test_support::GatedConfigDoctor::new(ports.config_doctor);
        ports.config_doctor = Arc::new(gated);
        // Retain the gate sender so only the request can report the worker exit.
        let _gate = Arc::clone(&ports.config_doctor);
        let now = std::time::Instant::now();
        let deadline = RequestDeadline::after_at(now, std::time::Duration::from_secs(1));
        let mut projection = StorageDoctorProjection::start(
            DoctorProjectionConfig {
                worker_count: 1,
                queue_depth: 1,
                ..DoctorProjectionConfig::default()
            },
            assembly.service_runtime.clone(),
            ports,
            Arc::new(NullObservability),
        )
        .expect("start bounded doctor projection");
        projection.frozen_clock = Some((deadline, std::time::Duration::from_secs(1)));
        projection.workers.handles[0].abort();
        let mut request = tokio::spawn(async move {
            projection
                .project(
                    DoctorQuery::default(),
                    DoctorProjectionContext::default(),
                    deadline,
                )
                .await
        });
        let failure = wait_for_doctor_entry(entered, &mut request)
            .await
            .expect_err("worker exit is reported");
        match failure {
            GateEntryFailure::RequestFailed(code) => {
                assert_eq!(code, atm_error::ATM_DAEMON_UNAVAILABLE)
            }
            other => panic!("unexpected gate failure: {other:?}"),
        }
    }

    #[tokio::test]
    async fn doctor_gate_reports_request_panic_before_entry() {
        let (_sender, entered) = tokio::sync::oneshot::channel();
        let mut request: tokio::task::JoinHandle<
            Result<atm_core::doctor::DoctorReport, sc_error::Error>,
        > = tokio::spawn(async { panic!("injected request panic") });
        match wait_for_doctor_entry(entered, &mut request).await {
            Err(GateEntryFailure::RequestPanicked(reason)) => {
                assert!(reason.contains("injected request panic"))
            }
            other => panic!("expected request panic, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn doctor_requests_report_worker_exit_after_entry() {
        let root = std::env::temp_dir().join(format!(
            "atm-runtime-doctor-worker-exit-after-{}",
            atm_storage::AtmMessageId::new()
        ));
        std::fs::create_dir_all(&root).expect("temporary runtime root");
        let assembly = open_isolated_sqlite_boundary(&root).expect("runtime assembly");
        let mut ports = assembly.doctor_ports.clone();
        let (gated, entered, release) =
            atm_runtime_test_support::GatedConfigDoctor::new(ports.config_doctor);
        ports.config_doctor = Arc::new(gated);
        let now = std::time::Instant::now();
        let deadline = RequestDeadline::after_at(now, std::time::Duration::from_secs(1));
        let mut projection = StorageDoctorProjection::start(
            DoctorProjectionConfig {
                worker_count: 1,
                queue_depth: 1,
                ..DoctorProjectionConfig::default()
            },
            assembly.service_runtime.clone(),
            ports,
            Arc::new(NullObservability),
        )
        .expect("start doctor projection");
        projection.frozen_clock = Some((deadline, std::time::Duration::from_secs(1)));
        let projection = Arc::new(projection);
        let held_projection = Arc::clone(&projection);
        let mut held = tokio::spawn(async move {
            held_projection
                .project(
                    DoctorQuery::default(),
                    DoctorProjectionContext::default(),
                    deadline,
                )
                .await
        });
        wait_for_doctor_entry(entered, &mut held)
            .await
            .expect("worker enters gate");
        let mut queued = Box::pin(projection.project(
            DoctorQuery::default(),
            DoctorProjectionContext::default(),
            deadline,
        ));
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(queued.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        projection.workers.handles[0].abort();
        release.send(()).expect("release blocking gate");
        let held_error = held
            .await
            .expect("request joins")
            .expect_err("held request reports worker exit");
        let queued_error = queued
            .await
            .expect_err("queued request reports worker exit");
        assert_eq!(held_error.fields().code, atm_error::ATM_DAEMON_UNAVAILABLE);
        assert_eq!(
            queued_error.fields().code,
            atm_error::ATM_DAEMON_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn all_team_projection_aggregates_each_roster_through_the_async_loop() {
        let root = std::env::temp_dir().join(format!(
            "atm-runtime-doctor-projection-{}",
            atm_storage::AtmMessageId::new()
        ));
        std::fs::create_dir_all(&root).expect("temporary runtime root");
        let assembly = open_isolated_sqlite_boundary(&root).expect("runtime assembly");
        let roster_store = assembly.shared_roster_store_arc();
        roster_store
            .save_roster(&roster("team-a"))
            .expect("team-a roster");
        roster_store
            .save_roster(&roster("team-b"))
            .expect("team-b roster");

        let calls = Arc::new(AtomicUsize::new(0));
        let endpoint = Arc::new(CountingEndpoint {
            calls: Arc::clone(&calls),
        });
        let ports = RuntimeDoctorPorts {
            codex_binary_probe: atm_core::doctor::CodexBinaryProbe::NotProbed,
            config_doctor: Arc::clone(&assembly.doctor_ports.config_doctor),
            mail_store_doctor: Arc::clone(&assembly.doctor_ports.mail_store_doctor),
            roster_store_doctor: Arc::clone(&assembly.doctor_ports.roster_store_doctor),
            herdr_breaker: Arc::clone(&assembly.doctor_ports.herdr_breaker),
            herdr_endpoint: endpoint,
        };
        let projection = StorageDoctorProjection::start(
            DoctorProjectionConfig::default(),
            assembly.service_runtime.clone(),
            ports,
            Arc::new(NullObservability),
        )
        .expect("doctor projection");

        let report = projection
            .project(
                DoctorQuery {
                    home_dir: root.clone(),
                    current_dir: root.clone(),
                    all_teams: true,
                    ..DoctorQuery::default()
                },
                DoctorProjectionContext::default(),
                RequestDeadline::after(std::time::Duration::from_secs(5)),
            )
            .await
            .expect("all-team projection");

        assert_eq!(report.team_rosters.len(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Release every SQLite handle before deleting the root: Windows
        // refuses to remove a directory whose files are still open. The
        // worker tasks own port clones, so wait (bounded) for the aborted
        // tasks to drop them before the assembly itself goes away.
        drop(projection);
        drop(roster_store);
        let release_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&assembly.doctor_ports.roster_store_doctor) > 1 {
            assert!(
                std::time::Instant::now() < release_deadline,
                "doctor workers still hold roster ports after 5s"
            );
            tokio::task::yield_now().await;
        }
        drop(assembly);
        std::fs::remove_dir_all(root).expect("remove temporary runtime root");
    }
}
