//! Composes the replacement daemon's queue workers, Herdr doctor probes, and
//! `StorageAndNudgeRouter` assembly into a single handler.
//!
//! This is the seam between [`crate::assemble_daemon_runtime`]'s storage/peer
//! bootstrap and the runtime's request-handling boundary: [`compose_queue_workers`]
//! wires the received-hook selector to AQ3's recovery-sweep handle, the Herdr
//! doctor adapters translate spawn-breaker and presence-probe state into
//! doctor findings, and [`build_replacement_handler`] assembles all of it,
//! plus the peer connection pool and daemon execution context, into the
//! router the runtime serves.

use std::path::PathBuf;
use std::sync::Arc;

use atm_core::api::RequestDeadline;
use atm_core::atm_temp::{EnvSource, ProcessEnvSource};
use atm_core::boundary::HookRunner;
use atm_core::doctor::{HerdrEndpointDoctor, HerdrEndpointObservation, HerdrRosterMember};

use atm_core::observability::ObservabilityPort;
use atm_core::peer_wire::PeerWireMode;
use atm_core::team_admin::MembersList;
use atm_core::types::HostName;
use atm_herdr::{
    HerdrBreakerState, HerdrClientConfig, HerdrDoctorProbe, HerdrProcessAdapter,
    HerdrProcessInvoker, HerdrSpawnBreaker,
};
#[cfg(test)]
use atm_http_runtime::HookedTaskCommands;
use atm_http_runtime::{
    ActiveHookSnapshot, HerdrQueueWakePump, PeerConnectionPool, PeerPoolConfig, PeerStreamAdapter,
    RuntimeHealth, StorageAndNudgeRouter, UnhookedRouter, shared_direct_peer_client,
};
use atm_runtime::RuntimeAssembly;
use atm_runtime::{DoctorProjectionConfig, HandoffConfig, StorageDoctorProjection};

use crate::DaemonLaunchIdentity;
use crate::bare_cli_runtime::BareCliRuntime;
use crate::herdr_config::DaemonHerdrConfig;
use crate::queue_drain;
use crate::received_hook_selector::ReceivedHookTransports;

struct ComposedStorageRouter {
    handler: StorageAndNudgeRouter,
    #[cfg(test)]
    runner: Arc<dyn HookRunner>,
    cron_runner: Arc<dyn atm_core::boundary::CronHookRunner>,
    dispatcher: Arc<UnhookedRouter>,
    local_host: Option<HostName>,
    #[cfg(test)]
    hook_filter: Arc<HookedTaskCommands>,
}

pub(crate) struct ReplacementHandler {
    pub(crate) handler: Arc<StorageAndNudgeRouter>,
    pub(crate) recovery_sweep: queue_drain::RecoverySweepHandle,
    #[cfg(test)]
    pub(crate) runner: Arc<dyn HookRunner>,
    pub(crate) cron_runner: Arc<dyn atm_core::boundary::CronHookRunner>,
    pub(crate) dispatcher: Arc<UnhookedRouter>,
    pub(crate) local_host: Option<HostName>,
    pub(crate) lifecycle_nudge_emitter: Arc<dyn atm_core::boundary::CronLifecycleNudgeEmitter>,
    #[cfg(test)]
    pub(crate) hook_filter: Arc<HookedTaskCommands>,
}

/// The bootstrap-owned peer transport selection passed as one coherent unit
/// into replacement-daemon composition. Runtime code receives only the
/// opaque established-stream adapter and validated pool bounds.
pub(crate) struct SelectedPeerAdapterSelection {
    pub(crate) adapter: Option<Arc<dyn PeerStreamAdapter>>,
    pub(crate) pool_config: PeerPoolConfig,
}

pub(crate) struct ReplacementHandlerConfig<F> {
    pub(crate) observability: Arc<dyn ObservabilityPort + Send + Sync>,
    pub(crate) selector_factory: F,
    pub(crate) daemon_launch_identity: DaemonLaunchIdentity,
    pub(crate) peer_wire_mode: PeerWireMode,
    pub(crate) peer_adapter_selection: SelectedPeerAdapterSelection,
    pub(crate) runtime_health: RuntimeHealth,
    pub(crate) diagnostic_counters:
        Option<Arc<dyn atm_core::observability_counters::DiagnosticCountersSource>>,
    pub(crate) bare_cli: BareCliRuntime,
    pub(crate) herdr_config: DaemonHerdrConfig,
    pub(crate) herdr_process: Option<Arc<dyn HerdrProcessAdapter>>,
    /// ATM home for daemon-originated writes: the router's normalized request
    /// roots and the queue-wake pump's escalation mail.
    pub(crate) daemon_home: PathBuf,
    #[cfg(feature = "test-support")]
    pub(crate) controlled_hook_deadline: Option<Arc<crate::hook_runner::ControlledHookDeadline>>,
}

fn compose_queue_workers<F>(
    runtime: atm_core::LocalServiceRuntime,
    selector_factory: F,
    herdr_process: Arc<dyn HerdrProcessAdapter>,
    runtime_health: RuntimeHealth,
    bare_cli: BareCliRuntime,
) -> (
    Arc<dyn atm_core::boundary::MessageReceivedHookSelector>,
    Arc<dyn atm_core::boundary::CronLifecycleNudgeEmitter>,
)
where
    F: FnOnce(
        atm_core::LocalServiceRuntime,
        Arc<dyn HerdrProcessAdapter>,
        RuntimeHealth,
        BareCliRuntime,
    ) -> ReceivedHookTransports,
{
    let transports = selector_factory(
        runtime.clone(),
        herdr_process,
        runtime_health.clone(),
        bare_cli,
    );
    (transports.selector, transports.lifecycle_nudge_emitter)
}

fn spawn_queue_workers(
    runtime: &atm_core::LocalServiceRuntime,
    pump: &Arc<HerdrQueueWakePump>,
    health: &RuntimeHealth,
) -> (
    queue_drain::RecoverySweepHandle,
    Arc<dyn atm_http_runtime::MemberStateTransitionSink>,
) {
    let sweep =
        queue_drain::spawn_recovery_sweep(runtime.clone(), Arc::clone(pump), health.clone());
    let sink = queue_drain::transition_sink(
        runtime.clone(),
        Arc::clone(pump),
        health.clone(),
        sweep.transition_tracker(),
    );
    (sweep, sink)
}

struct HerdrBreakerDoctorAdapter {
    breaker: Arc<HerdrSpawnBreaker>,
}

impl atm_core::boundary::sealed::Sealed for HerdrBreakerDoctorAdapter {}

impl atm_core::doctor::HerdrBreakerDoctor for HerdrBreakerDoctorAdapter {
    fn report(&self) -> atm_core::doctor::HerdrBreakerDoctorReport {
        let snapshot = self.breaker.snapshot();
        let retry_after = match snapshot.state {
            HerdrBreakerState::Closed => return Default::default(),
            HerdrBreakerState::Open { retry_after } => retry_after,
            HerdrBreakerState::HalfOpen => std::time::Duration::ZERO,
        };
        atm_core::doctor::HerdrBreakerDoctorReport {
            state: atm_core::doctor::report::HerdrBreakerDoctorState::Open,
            retry_after_ms: Some(retry_after.as_millis() as u64),
            consecutive_failures: Some(snapshot.consecutive_failures),
            last_error_code: snapshot.last_error_code,
            last_error_detail: snapshot.last_error_detail,
        }
    }
}

/// The sole production endpoint-doctor adapter. It groups one immutable
/// roster snapshot by its configured Herdr session before calling the concrete
/// probe, so no member is queried twice and the configuration decision cannot
/// drift between grouping and observation.
pub(crate) struct HerdrEndpointDoctorAdapter {
    pub(crate) probe: HerdrDoctorProbe,
}

impl atm_core::boundary::sealed::Sealed for HerdrEndpointDoctorAdapter {}

/// Partitions the single doctor roster snapshot into deterministic Herdr
/// endpoint probe inputs. The default server is ordered before named sessions;
/// members retain their original roster ordinal inside each partition.
fn herdr_roster_groups(
    roster: &MembersList,
) -> Vec<(Option<atm_core::HerdrSession>, Vec<HerdrRosterMember>)> {
    let mut sessions = roster
        .members
        .iter()
        .filter_map(|member| match member.local_backend.as_ref() {
            Some(atm_core::LocalMessageReceivedBackend::Herdr { session, .. }) => {
                Some(session.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    sessions.sort_by(|left, right| {
        left.as_ref()
            .map_or("", atm_core::HerdrSession::as_str)
            .cmp(right.as_ref().map_or("", atm_core::HerdrSession::as_str))
    });
    sessions.dedup();

    sessions
        .into_iter()
        .map(|session| {
            let members = roster
                .members
                .iter()
                .enumerate()
                .filter_map(|(ordinal, member)| match member.local_backend.as_ref() {
                    Some(atm_core::LocalMessageReceivedBackend::Herdr {
                        session: member_session,
                        agent,
                    }) if *member_session == session => {
                        atm_core::delivery_channel::resolve_herdr_agent_target(
                            &member.name,
                            agent.clone(),
                            "herdr_endpoint_doctor",
                        )
                        .map(|herdr_agent| HerdrRosterMember {
                            ordinal,
                            name: member.name.clone(),
                            herdr_agent,
                        })
                    }
                    _ => None,
                })
                .collect();
            (session, members)
        })
        .collect()
}

impl HerdrEndpointDoctor for HerdrEndpointDoctorAdapter {
    fn observe<'a>(
        &'a self,
        roster: &'a MembersList,
        caller_deadline: RequestDeadline,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Vec<HerdrEndpointObservation>> + Send + 'a>,
    > {
        Box::pin(async move {
            let groups = herdr_roster_groups(roster);
            let mut observations = Vec::with_capacity(groups.len());
            for (session, members) in groups {
                observations.push(
                    self.probe
                        .observe(session.as_ref(), &members, caller_deadline)
                        .await,
                );
            }
            observations
        })
    }
}

pub(crate) fn build_replacement_handler(
    mut assembly: RuntimeAssembly,
    config: ReplacementHandlerConfig<
        impl FnOnce(
            atm_core::LocalServiceRuntime,
            Arc<dyn HerdrProcessAdapter>,
            RuntimeHealth,
            BareCliRuntime,
        ) -> ReceivedHookTransports,
    >,
) -> Result<ReplacementHandler, sc_error::Error> {
    let ReplacementHandlerConfig {
        observability,
        selector_factory,
        daemon_launch_identity,
        peer_wire_mode,
        peer_adapter_selection,
        runtime_health,
        diagnostic_counters,
        bare_cli,
        herdr_config,
        herdr_process,
        daemon_home,
        #[cfg(feature = "test-support")]
        controlled_hook_deadline,
    } = config;
    let herdr_process = resolve_herdr_process(&mut assembly, herdr_process, herdr_config.client);
    let queue_wake_process = Arc::clone(&herdr_process);
    let (selector, lifecycle_nudge_emitter) = compose_queue_workers(
        assembly.service_runtime.clone(),
        selector_factory,
        herdr_process,
        runtime_health.clone(),
        bare_cli.clone(),
    );
    let queue_wake_pump = build_queue_wake_pump(
        &assembly,
        selector.clone(),
        runtime_health.clone(),
        queue_wake_process,
        daemon_home.clone(),
    )?;
    let (recovery_sweep, transition_sink) =
        spawn_queue_workers(&assembly.service_runtime, &queue_wake_pump, &runtime_health);
    let composed = compose_storage_router(
        assembly,
        daemon_home,
        observability,
        selector,
        runtime_health,
        diagnostic_counters,
        bare_cli,
        transition_sink,
        queue_wake_pump,
        daemon_launch_identity,
        peer_wire_mode,
        peer_adapter_selection,
        #[cfg(feature = "test-support")]
        controlled_hook_deadline,
    )?;
    Ok(ReplacementHandler {
        handler: Arc::new(composed.handler),
        recovery_sweep,
        #[cfg(test)]
        runner: composed.runner,
        cron_runner: composed.cron_runner,
        dispatcher: composed.dispatcher,
        local_host: composed.local_host,
        lifecycle_nudge_emitter,
        #[cfg(test)]
        hook_filter: composed.hook_filter,
    })
}

fn unregistered_host(env: &impl EnvSource) -> String {
    ["HOSTNAME", "COMPUTERNAME"]
        .into_iter()
        .filter_map(|key| env.var(key))
        .find(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

#[allow(clippy::too_many_arguments)]
fn compose_storage_router(
    assembly: RuntimeAssembly,
    daemon_home: PathBuf,
    observability: Arc<dyn ObservabilityPort + Send + Sync>,
    selector: Arc<dyn atm_core::boundary::MessageReceivedHookSelector>,
    runtime_health: RuntimeHealth,
    diagnostic_counters: Option<
        Arc<dyn atm_core::observability_counters::DiagnosticCountersSource>,
    >,
    bare_cli: BareCliRuntime,
    transition_sink: Arc<dyn atm_http_runtime::MemberStateTransitionSink>,
    queue_wake_pump: Arc<HerdrQueueWakePump>,
    daemon_launch_identity: DaemonLaunchIdentity,
    peer_wire_mode: PeerWireMode,
    peer_adapter_selection: SelectedPeerAdapterSelection,
    #[cfg(feature = "test-support")] controlled_hook_deadline: Option<
        Arc<crate::hook_runner::ControlledHookDeadline>,
    >,
) -> Result<ComposedStorageRouter, sc_error::Error> {
    let snapshot = Arc::new(ActiveHookSnapshot::deferred(
        assembly.service_runtime.hook_registration_store()?,
    ));
    let (runner, cron_runner) = compose_hook_runners(
        #[cfg(feature = "test-support")]
        controlled_hook_deadline,
    );
    let async_mailbox_runtime = assembly
        .async_mailbox_runtime
        .clone()
        .with_state_handoff(HandoffConfig::default())?;
    let doctor_projection = build_doctor_projection(&assembly, Arc::clone(&observability))?;
    let task_telemetry = assembly.task_telemetry.clone();
    let peer_port_resolver = assembly.peer_port_resolver();
    let handler = StorageAndNudgeRouter::new(
        assembly.service_runtime,
        observability,
        selector,
        daemon_home,
        runtime_health,
        shared_direct_peer_client()?,
    )
    .with_async_mailbox_runtime(Arc::new(async_mailbox_runtime))
    .with_peer_port_resolver(peer_port_resolver)
    .with_doctor_projection(Arc::new(doctor_projection))
    .with_maintenance(queue_wake_pump)
    .with_diagnostic_counters_option(diagnostic_counters)
    .with_member_state_transition_sink(transition_sink)
    .with_bare_cli_fifo(bare_cli.fifo(), bare_cli.queue_full_drops())
    .with_daemon_context(atm_core::doctor::DoctorExecutionContext {
        team: daemon_launch_identity.team.clone(),
        identity: daemon_launch_identity.identity.clone(),
        version: Some(atm_core::protocol::ReleaseVersion::current()),
        cli_schema_version: Some(atm_core::protocol::CLI_SCHEMA_VERSION),
        http_api_version: Some(atm_core::protocol::HttpApiVersion::current()),
        peer_wire_security: Some(peer_wire_mode.security().into()),
    })
    .with_task_telemetry(task_telemetry);
    let local_host =
        crate::daemon_atm_config(&ProcessEnvSource).and_then(|config| config.local_host);
    let handler = add_peer_connection_pool(handler, peer_adapter_selection)
        .with_host_context(local_host.clone(), unregistered_host(&ProcessEnvSource));
    let dispatcher = Arc::new(handler.unhooked());
    let filter = handler.compose_hook_filter(snapshot, runner.clone(), dispatcher.clone());
    Ok(ComposedStorageRouter {
        handler: handler.with_hook_filter(Arc::clone(&filter)),
        #[cfg(test)]
        runner,
        cron_runner,
        dispatcher,
        local_host,
        #[cfg(test)]
        hook_filter: filter,
    })
}

fn compose_hook_runners(
    #[cfg(feature = "test-support")] controlled_hook_deadline: Option<
        Arc<crate::hook_runner::ControlledHookDeadline>,
    >,
) -> (
    Arc<dyn HookRunner>,
    Arc<dyn atm_core::boundary::CronHookRunner>,
) {
    let daemon_runner = Arc::new({
        #[cfg(feature = "test-support")]
        if let Some(deadline) = controlled_hook_deadline {
            crate::hook_runner::DaemonHookRunner::with_controlled_deadline(
                &ProcessEnvSource,
                deadline,
            )
        } else {
            crate::hook_runner::DaemonHookRunner::new(&ProcessEnvSource)
        }
        #[cfg(not(feature = "test-support"))]
        crate::hook_runner::DaemonHookRunner::new(&ProcessEnvSource)
    });
    let runner: Arc<dyn HookRunner> = daemon_runner.clone();
    let cron_runner: Arc<dyn atm_core::boundary::CronHookRunner> = daemon_runner;
    (runner, cron_runner)
}

fn build_queue_wake_pump(
    assembly: &RuntimeAssembly,
    selector: Arc<dyn atm_core::boundary::MessageReceivedHookSelector>,
    runtime_health: RuntimeHealth,
    herdr_process: Arc<dyn HerdrProcessAdapter>,
    daemon_home: PathBuf,
) -> Result<Arc<HerdrQueueWakePump>, sc_error::Error> {
    let pump = HerdrQueueWakePump::new(
        assembly.service_runtime.clone(),
        selector,
        runtime_health,
        herdr_process,
    )
    .with_daemon_home(daemon_home)
    .with_task_telemetry(assembly.task_telemetry.clone());
    #[cfg(test)]
    let pump = queue_wake_probe::attach(pump);
    Ok(Arc::new(pump))
}

/// Test-only access to the composed queue-wake pump. A test arms a clock on
/// its own thread before composing; composition installs it on the pump and
/// keeps a clone, which shares every piece of pump state.
#[cfg(test)]
pub(crate) mod queue_wake_probe {
    use std::cell::RefCell;
    use std::sync::Arc;

    use atm_core::types::IsoTimestamp;
    use atm_http_runtime::HerdrQueueWakePump;

    pub(crate) type Clock = Arc<dyn Fn() -> IsoTimestamp + Send + Sync>;

    thread_local! {
        static ARMED: RefCell<Option<Clock>> = const { RefCell::new(None) };
        static COMPOSED: RefCell<Option<HerdrQueueWakePump>> = const { RefCell::new(None) };
    }

    pub(crate) fn arm(clock: Clock) {
        ARMED.with(|armed| *armed.borrow_mut() = Some(clock));
    }

    pub(super) fn attach(pump: HerdrQueueWakePump) -> HerdrQueueWakePump {
        let Some(clock) = ARMED.with(|armed| armed.borrow_mut().take()) else {
            return pump;
        };
        let pump = pump.with_clock(clock);
        COMPOSED.with(|composed| *composed.borrow_mut() = Some(pump.clone()));
        pump
    }

    pub(crate) fn take() -> Option<HerdrQueueWakePump> {
        COMPOSED.with(|composed| composed.borrow_mut().take())
    }
}

fn build_doctor_projection(
    assembly: &RuntimeAssembly,
    observability: Arc<dyn ObservabilityPort + Send + Sync>,
) -> Result<StorageDoctorProjection, sc_error::Error> {
    StorageDoctorProjection::start(
        DoctorProjectionConfig {
            reader_lanes: assembly.reader_lanes,
            ..DoctorProjectionConfig::default()
        },
        assembly.service_runtime.clone(),
        assembly.doctor_ports.clone(),
        observability,
    )
}

fn add_peer_connection_pool(
    handler: StorageAndNudgeRouter,
    selection: SelectedPeerAdapterSelection,
) -> StorageAndNudgeRouter {
    match selection.adapter {
        Some(adapter) => handler
            .with_peer_connection_pool(PeerConnectionPool::new(selection.pool_config, adapter)),
        None => handler,
    }
}

fn resolve_herdr_process(
    assembly: &mut RuntimeAssembly,
    herdr_process: Option<Arc<dyn HerdrProcessAdapter>>,
    herdr_config: HerdrClientConfig,
) -> Arc<dyn HerdrProcessAdapter> {
    match herdr_process {
        Some(process) => process,
        None => {
            let herdr_breaker = Arc::new(HerdrSpawnBreaker::new());
            let process: Arc<dyn HerdrProcessAdapter> = Arc::new(HerdrProcessInvoker::new(
                Arc::clone(&herdr_breaker),
                herdr_config.clone(),
            ));
            assembly.doctor_ports.herdr_breaker = Arc::new(HerdrBreakerDoctorAdapter {
                breaker: Arc::clone(&herdr_breaker),
            });
            assembly.doctor_ports.herdr_endpoint = Arc::new(HerdrEndpointDoctorAdapter {
                probe: HerdrDoctorProbe::new(herdr_config.clone()),
            });
            process
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unregistered_host_uses_the_first_nonempty_environment_value() {
        use atm_core::test_support::FakeEnvSource;

        for (hostname, computer, expected) in [
            (Some("hostname"), Some("computer"), "hostname"),
            (Some(" "), Some("computer"), "computer"),
            (None, None, "unknown"),
        ] {
            let env = FakeEnvSource::new([("HOSTNAME", hostname), ("COMPUTERNAME", computer)]);
            assert_eq!(super::unregistered_host(&env), expected);
        }
    }

    use atm_core::schema::HomeDirPath;
    use atm_core::team_admin::MemberSummary;
    use atm_core::types::{AgentName, ModelName, TeamName};
    use atm_core::{HerdrSession, LocalMessageReceivedBackend, RosterHarness};

    use super::herdr_roster_groups;

    fn herdr_member(name: &str, session: Option<&str>) -> MemberSummary {
        MemberSummary {
            name: AgentName::from_validated(name.to_owned()),
            agent_id: String::new(),
            agent_type: String::new(),
            harness: RosterHarness::ClaudeCode,
            model: ModelName::default(),
            joined_at: None,
            tmux_pane_id: None,
            backend: None,
            herdr_session: None,
            alias: None,
            local_backend: Some(LocalMessageReceivedBackend::Herdr {
                session: session.map(|value| HerdrSession::new(value).expect("valid test session")),
                agent: None,
            }),
            home_dir: HomeDirPath::default(),
            live_cwd: None,
            host: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn herdr_roster_groups_deduplicate_sessions_and_preserve_member_ordinals() {
        let roster = atm_core::team_admin::MembersList {
            team: TeamName::from_validated("test-team"),
            members: vec![
                herdr_member("default-first", None),
                herdr_member("beta", Some("beta")),
                herdr_member("default-second", None),
                herdr_member("alpha", Some("alpha")),
                herdr_member("beta-second", Some("beta")),
            ],
        };

        let groups = herdr_roster_groups(&roster);

        assert_eq!(groups.len(), 3, "one probe input per unique endpoint");
        assert_eq!(groups[0].0, None);
        assert_eq!(
            groups[0]
                .1
                .iter()
                .map(|member| member.ordinal)
                .collect::<Vec<_>>(),
            vec![0, 2]
        );
        assert_eq!(
            groups[1].0.as_ref().map(HerdrSession::as_str),
            Some("alpha")
        );
        assert_eq!(groups[1].1[0].ordinal, 3);
        assert_eq!(groups[2].0.as_ref().map(HerdrSession::as_str), Some("beta"));
        assert_eq!(
            groups[2]
                .1
                .iter()
                .map(|member| member.ordinal)
                .collect::<Vec<_>>(),
            vec![1, 4]
        );
    }

    #[test]
    fn herdr_endpoint_doctor_skips_a_nonconforming_canonical_name_without_panicking() {
        let roster = atm_core::team_admin::MembersList {
            team: TeamName::from_validated("test-team"),
            members: vec![herdr_member("TeamLead", None)],
        };

        let groups = herdr_roster_groups(&roster);
        assert_eq!(groups.len(), 1, "the endpoint partition is retained");
        assert!(
            groups[0].1.is_empty(),
            "an invalid fallback target must not reach the Herdr doctor probe"
        );
    }
}
