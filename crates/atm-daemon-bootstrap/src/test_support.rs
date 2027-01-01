//! Feature-gated deterministic daemon composition for CLI integration tests.
//!
//! This fixture installs the same typed cron execution path as the daemon. It
//! substitutes only test-owned storage, clock, jitter, and received-hook
//! transports; it does not expose the test-only cron constructor.

use std::ffi::OsString;
use std::net::Ipv4Addr;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atm_core::api::{ApiRequest, AuthenticatedIngress, RequestDeadline};
use atm_core::boundary::{CronSchedule, PendingCronDelivery};
use atm_core::{DirectSessionConfig, LocalServiceRuntime};

use atm_core::observability::NullObservability;
use atm_core::protocol::{RequestEnvelope, ResponseEnvelope};
use atm_core::test_support::{HANG_GUARD, TEST_RECIPIENT, TEST_SENDER, TEST_TEAM};
use atm_core::types::{AgentName, TeamName};
use atm_cron::{AtmCron, AtmCronTestAccess, CronWorkerHandle, ManualClock};
use atm_http_runtime::{
    CanonicalWriteHandler, HttpRuntime, HttpRuntimeBuilder, HttpRuntimeConfig, LoopbackTcpConfig,
    NonZeroDuration, Running, RuntimeHealth, RuntimeLimits, RuntimeTimeouts, StorageAndNudgeRouter,
};
use atm_runtime::RuntimeAssembly;
use atm_runtime_test_support::open_isolated_sqlite_boundary;

use crate::cron_composition::{RuntimeCronComposition, compose_controlled};
use crate::owner_gate::DaemonOwnerGuard;
use crate::replacement_handler::{
    ReplacementHandler, ReplacementHandlerConfig, SelectedPeerAdapterSelection,
    build_replacement_handler,
};
use crate::{DaemonLaunchIdentity, queue_drain};
use atm_herdr::testing::FakeHerdrProcessAdapter;
use sc_error::Error;

/// Locate the fake Codex executable built by Cargo for integration tests.
pub fn fake_codex_binary() -> Result<std::path::PathBuf, String> {
    let current = std::env::current_exe().map_err(|error| error.to_string())?;
    // Cargo can run tests from deps/ or a nested build/.../out/ directory.
    let executable = format!("fake-codex{}", std::env::consts::EXE_SUFFIX);
    current.ancestors().map(|path| path.join(&executable)).find(|path| path.is_file())
        .ok_or_else(|| format!(
            "Cannot find {executable} above {}. Run cargo build -p atm-daemon-bootstrap --features test-support --bin fake-codex.",
            current.display(),
        ))
}

fn build_fixture_handler(
    home: &Path,
    assembly: RuntimeAssembly,
    herdr_process: Arc<FakeHerdrProcessAdapter>,
    direct: DirectSessionConfig,
    env: Vec<(OsString, OsString)>,
    controlled_hook_deadline: Option<Arc<crate::hook_runner::ControlledHookDeadline>>,
) -> Result<ReplacementHandler, Error> {
    build_replacement_handler(
        assembly,
        ReplacementHandlerConfig {
            observability: Arc::new(NullObservability),
            selector_factory: move |runtime, herdr, health, bare_cli| {
                crate::received_hook_selector::fixture_received_hook_transports(
                    runtime, herdr, health, bare_cli, direct, env,
                )
            },
            daemon_launch_identity: DaemonLaunchIdentity::default(),
            peer_wire_mode: atm_core::peer_wire::PeerWireMode::plaintext_test(),
            peer_adapter_selection: SelectedPeerAdapterSelection {
                adapter: None,
                pool_config: Default::default(),
            },
            runtime_health: RuntimeHealth::default(),
            diagnostic_counters: None,
            bare_cli: Default::default(),
            herdr_config: Default::default(),
            herdr_process: Some(herdr_process),
            daemon_home: home.into(),
            controlled_hook_deadline,
        },
    )
}

/// Harness selection for a member of the fixture's canonical test team.
pub enum FixtureHarness {
    Claude,
    Codex,
    /// A member that uses the configured fallback with no session registration.
    /// The fixture substitutes the recording Herdr adapter for pane delivery.
    Tmux,
}

/// A roster entry owned by the test.
pub struct FixtureMember {
    pub name: AgentName,
    pub harness: FixtureHarness,
}

/// Real local HTTP server over isolated storage and the production receiver selector.
pub struct DirectSessionDaemonFixture {
    server: HttpRuntime<Running>,
    recovery_sweep: queue_drain::RecoverySweepHandle,
    herdr: Arc<FakeHerdrProcessAdapter>,
    endpoint: PathBuf,
    _owner: DaemonOwnerGuard,
    home: tempfile::TempDir,
}

impl DirectSessionDaemonFixture {
    pub async fn start(
        members: &[FixtureMember],
        direct: DirectSessionConfig,
    ) -> Result<Self, Error> {
        Self::start_with_codex_env(members, direct, Vec::new()).await
    }

    /// Starts a daemon with additional environment entries for its Codex child only.
    pub async fn start_with_codex_env(
        members: &[FixtureMember],
        direct: DirectSessionConfig,
        env: Vec<(OsString, OsString)>,
    ) -> Result<Self, Error> {
        let home = tempfile::tempdir().map_err(|error| {
            atm_error::atm_config_parse_failed("create direct session fixture home")
                .with_source(error)
        })?;
        let assembly = open_isolated_sqlite_boundary(home.path())?.for_daemon();
        seed_direct_session_roster(&assembly, members)?;
        let herdr = Arc::new(FakeHerdrProcessAdapter::default());
        let ReplacementHandler {
            handler,
            recovery_sweep,
            ..
        } = build_fixture_handler(home.path(), assembly, herdr.clone(), direct, env, None)?;
        let owner = DaemonOwnerGuard::acquire_at(
            home.path()
                .join(atm_core::home::HOST_RUNTIME_OWNER_LOCK_FILE),
        )?;
        let endpoint = home
            .path()
            .join(atm_core::local_http::LOCAL_HTTP_RECORD_FILENAME);
        let server = HttpRuntimeBuilder::new(
            fixture_http_config(home.path(), endpoint.clone(), &owner)?,
            handler,
        )
        .build()?;
        let server = tokio::time::timeout(HANG_GUARD, server.start())
            .await
            .map_err(|error| atm_error::atm_wait_timeout(error.to_string()))??;
        Ok(Self {
            server,
            recovery_sweep,
            herdr,
            endpoint,
            _owner: owner,
            home,
        })
    }

    pub fn endpoint(&self) -> &Path {
        &self.endpoint
    }

    pub fn home(&self) -> &Path {
        self.home.path()
    }

    pub fn herdr_calls(&self) -> Vec<atm_herdr::testing::FakeHerdrCall> {
        self.herdr.calls()
    }

    pub async fn shutdown(self) -> Result<(), Error> {
        let deadline = tokio::time::Instant::now() + HANG_GUARD;
        let server = self.server.begin_shutdown();
        self.recovery_sweep.shutdown(deadline).await;
        server.finish(deadline).await.map(|_| ())
    }
}

fn seed_direct_session_roster(
    assembly: &RuntimeAssembly,
    members: &[FixtureMember],
) -> Result<(), Error> {
    let team: TeamName = TEST_TEAM.parse()?;
    let roster = members
        .iter()
        .map(|member| atm_core::boundary::RosterEntry {
            harness_session: None,
            team_name: team.clone(),
            agent_name: member.name.clone(),
            member_kind: atm_storage::RosterMemberKind::Permanent,
            harness: match member.harness {
                FixtureHarness::Claude | FixtureHarness::Tmux => {
                    atm_storage::RosterHarness::ClaudeCode
                }
                FixtureHarness::Codex => atm_storage::RosterHarness::CodexCli,
            },
            agent_type: Default::default(),
            model: Default::default(),
            recipient_pane_id: None,
            metadata_json: atm_core::delivery_channel::test_backend_type_metadata("herdr"),
        })
        .collect();
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&atm_storage::RosterSnapshot {
            team_name: team,
            members: roster,
            refreshed_at: None,
        })
        .map(|_| ())
}

fn fixture_http_config(
    home: &Path,
    endpoint: PathBuf,
    owner: &DaemonOwnerGuard,
) -> Result<HttpRuntimeConfig, Error> {
    #[cfg(unix)]
    let socket = {
        let metadata = std::fs::metadata(home).map_err(|error| {
            atm_error::atm_daemon_unavailable_default("inspect direct-session fixture ownership")
                .with_source(error)
        })?;
        crate::unix_socket_config_for_uid(home, metadata.uid())
    };
    #[cfg(not(unix))]
    let _ = home;
    Ok(HttpRuntimeConfig::new(
        LoopbackTcpConfig::new(
            (Ipv4Addr::LOCALHOST, 0).into(),
            endpoint,
            owner.instance_id(),
        ),
        #[cfg(unix)]
        socket,
        RuntimeLimits::new(
            (crate::DEFAULT_MESSAGE_MAX_BYTES + crate::CANONICAL_WRITE_ENVELOPE_OVERHEAD_BYTES)
                .try_into()
                .unwrap(),
            128.try_into().unwrap(),
        ),
        RuntimeTimeouts::new(NonZeroDuration::new(crate::SERVER_REQUEST_BUDGET).unwrap()),
    ))
}

/// A deterministic, SQLite-backed composition for CLI integration tests.
///
/// Requests execute through the production replacement router, and cron is
/// installed through the production typed composition path. There is no
/// listener, fake scheduler, or environment-selected authority.
pub struct ControlledCronComposition {
    root: Arc<tempfile::TempDir>,
    runtime: LocalServiceRuntime,
    handler: Arc<StorageAndNudgeRouter>,
    cron: Arc<AtmCron>,
    clock: Arc<ManualClock>,
    cron_worker: Mutex<Option<CronWorkerHandle>>,
    herdr_process: Arc<atm_herdr::testing::FakeHerdrProcessAdapter>,
    recovery_sweep: queue_drain::RecoverySweepHandle,
}

impl ControlledCronComposition {
    /// Creates a fresh isolated SQLite composition with deterministic time.
    pub fn new() -> Result<Self, sc_error::Error> {
        let root = tempfile::tempdir().map_err(|source| {
            atm_error::atm_config_parse_failed("failed to create controlled cron fixture root")
                .with_source(source)
        })?;
        Self::from_root(Arc::new(root))
    }

    fn from_root(root: Arc<tempfile::TempDir>) -> Result<Self, sc_error::Error> {
        let assembly = open_isolated_sqlite_boundary(root.path())?.for_daemon();
        Self::seed_roster(&assembly)?;
        let runtime = assembly.service_runtime.clone();
        let herdr_process = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
        let controlled_hook_deadline = Arc::new(crate::hook_runner::ControlledHookDeadline::new());
        let crate::replacement_handler::ReplacementHandler {
            handler,
            recovery_sweep,
            cron_runner,
            dispatcher,
            local_host,
            lifecycle_nudge_emitter,
            ..
        } = build_fixture_handler(
            root.path(),
            assembly,
            herdr_process.clone(),
            DirectSessionConfig::parse("")?,
            Vec::new(),
            Some(controlled_hook_deadline),
        )?;
        let clock = Arc::new(ManualClock::new(
            "2026-10-24T00:00:00Z"
                .parse()
                .expect("fixed test timestamp is valid"),
        ));
        let cron = compose_controlled(
            RuntimeCronComposition {
                handler: handler.as_ref(),
                runtime: &runtime,
                dispatcher,
                host: local_host,
                cron_runner,
                lifecycle_nudge_emitter,
            },
            Arc::clone(&clock),
        )?;
        Ok(Self {
            root,
            runtime,
            handler,
            cron,
            clock,
            cron_worker: Mutex::new(None),
            herdr_process,
            recovery_sweep,
        })
    }

    fn seed_roster(assembly: &RuntimeAssembly) -> Result<(), sc_error::Error> {
        let team: atm_core::types::TeamName = TEST_TEAM.parse()?;
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&atm_storage::RosterSnapshot {
                team_name: team.clone(),
                members: [TEST_SENDER, TEST_RECIPIENT]
                    .into_iter()
                    .map(|name| atm_core::boundary::RosterEntry {
                        harness_session: None,
                        team_name: team.clone(),
                        agent_name: name.parse().expect("fixed test agent name is valid"),
                        member_kind: atm_storage::RosterMemberKind::Permanent,
                        harness: atm_storage::RosterHarness::PythonGraft,
                        agent_type: Default::default(),
                        model: Default::default(),
                        recipient_pane_id: None,
                        metadata_json: if name == TEST_RECIPIENT {
                            serde_json::json!({
                                atm_core::delivery_channel::BACKEND_TYPE_METADATA_KEY: "herdr",
                                "alias": TEST_RECIPIENT
                            })
                            .as_object()
                            .expect("fixed test metadata is an object")
                            .clone()
                        } else {
                            Default::default()
                        },
                    })
                    .collect(),
                refreshed_at: None,
            })
            .map(|_| ())
    }

    /// Executes one decoded CLI request through the production router.
    pub async fn execute(
        &self,
        request: RequestEnvelope,
    ) -> Result<ResponseEnvelope, sc_error::Error> {
        CanonicalWriteHandler::dispatch_with_request_id(
            self.handler.as_ref(),
            ApiRequest::new(request),
            AuthenticatedIngress::Local,
            RequestDeadline::after(Duration::from_secs(60)),
            atm_core::protocol::next_request_id(),
        )
        .await
        .map(atm_core::api::ApiResponse::into_inner)
    }

    /// Advances the fixture's owned clock without timing or scheduler races.
    pub fn advance_clock(&self, duration: chrono::Duration) {
        self.clock.advance(duration);
    }

    /// Returns the isolated working directory supplied to real hook modules.
    pub fn root_path(&self) -> &Path {
        self.root.path()
    }

    /// Starts the production cron worker and waits until its manual clock is parked.
    pub async fn start_cron_worker(&self) -> Result<(), sc_error::Error> {
        let worker = self.cron.start_worker().await?;
        {
            let mut slot = self
                .cron_worker
                .lock()
                .expect("controlled cron worker lock poisoned");
            debug_assert!(slot.is_none(), "cron worker can only start once");
            *slot = Some(worker);
        }
        self.clock.wait_parks_above(0).await;
        Ok(())
    }

    /// Advances the manual clock to a completed worker cycle without wall-clock sleeps.
    pub async fn advance_clock_settled(&self, duration: chrono::Duration) {
        self.clock.advance_settled(duration).await;
    }

    /// Advances the controlled clock and waits for this schedule generation's
    /// next run to finish dispatch and durable outcome recording.
    pub async fn advance_clock_and_wait_for_run(
        &self,
        schedule: &CronSchedule,
        duration: chrono::Duration,
    ) -> Result<(), sc_error::Error> {
        self.advance_clock_and_wait_for_runs(&[schedule], duration)
            .await
    }

    /// Advances once after registering completions for every supplied schedule.
    ///
    /// Registering each waiter before moving the controlled clock makes a shared
    /// tick observable without a second advance that could trigger an unrelated
    /// recurrence.
    pub async fn advance_clock_and_wait_for_runs(
        &self,
        schedules: &[&CronSchedule],
        duration: chrono::Duration,
    ) -> Result<(), sc_error::Error> {
        let completions = schedules
            .iter()
            .map(|schedule| self.cron.register_run_completion(schedule))
            .collect::<Vec<_>>();
        self.clock.advance_settled(duration).await;
        for completion in completions {
            completion.wait().await?;
        }
        Ok(())
    }

    /// Reads the durable cron state after a controlled run barrier completes.
    ///
    /// This test-support diagnostic deliberately observes the production
    /// schedule and transition stores rather than inferring delivery from
    /// worker completion alone. Pending intents retain the canonical payload
    /// and any reconciliation cause when delivery did not finish.
    pub fn persisted_cron_diagnostics(
        &self,
    ) -> Result<(Vec<CronSchedule>, Vec<PendingCronDelivery>), sc_error::Error> {
        let schedules = self.runtime.cron_schedule_store()?.active_all()?;
        let pending = self.runtime.cron_transition_store()?.pending(128)?;
        Ok((schedules, pending))
    }

    /// Returns the typed runner error from the original controlled execution.
    ///
    /// The observer lives at the typed engine boundary, so this does not rerun
    /// the module or change the stable, generic durable cron failure record.
    pub fn original_cron_runner_failure(&self, schedule: &CronSchedule) -> Option<sc_error::Error> {
        self.cron.original_runner_failure(schedule)
    }

    /// Stops the production worker after all in-flight deterministic work settles.
    pub async fn shutdown_cron_worker(&self) {
        let worker = self
            .cron_worker
            .lock()
            .expect("controlled cron worker lock poisoned")
            .take();
        if let Some(worker) = worker {
            worker
                .shutdown(tokio::time::Instant::now() + Duration::from_secs(1))
                .await;
        }
    }

    /// Returns the direct Herdr calls made by the production lifecycle transport.
    pub fn herdr_calls(&self) -> Vec<atm_herdr::testing::FakeHerdrCall> {
        self.herdr_process.calls()
    }

    /// Whether the production lifecycle transport emitted a concrete Herdr prompt.
    #[must_use]
    pub fn has_herdr_prompt(&self, recipient: &str, expected_text: &str) -> bool {
        self.herdr_process.calls().iter().any(|call| {
            matches!(
                call,
                atm_herdr::testing::FakeHerdrCall::Prompt { agent, text, .. }
                    if agent == recipient && text == expected_text
            )
        })
    }

    /// Rebuilds the production composition over the same isolated SQLite data.
    pub async fn reopen(self) -> Result<Self, sc_error::Error> {
        self.shutdown_cron_worker().await;
        let Self {
            root,
            runtime,
            handler,
            cron,
            clock,
            cron_worker: _,
            herdr_process: _,
            recovery_sweep,
        } = self;
        recovery_sweep
            .shutdown(tokio::time::Instant::now() + Duration::from_secs(1))
            .await;
        drop((handler, cron, clock, runtime));
        Self::from_root(root)
    }
}

#[cfg(test)]
mod tests {
    use atm_core::hook::CronListQuery;
    use atm_core::protocol::{RequestEnvelope, ResponseEnvelope};
    use atm_core::test_support::{TEST_SENDER, TEST_TEAM};

    use super::ControlledCronComposition;

    #[tokio::test]
    async fn composition_executes_and_reopens_over_the_same_sqlite_state() {
        let composition = ControlledCronComposition::new().expect("compose fixture");
        let list = || {
            RequestEnvelope::CronList(CronListQuery {
                caller_identity: TEST_SENDER.parse().expect("fixed test sender"),
                caller_team: TEST_TEAM.parse().expect("fixed test team"),
                phase: None,
            })
        };

        assert!(matches!(
            composition.execute(list()).await.expect("execute list"),
            ResponseEnvelope::CronList(rows) if rows.is_empty()
        ));

        let reopened = composition.reopen().await.expect("reopen fixture");
        assert!(matches!(
            reopened.execute(list()).await.expect("execute reopened list"),
            ResponseEnvelope::CronList(rows) if rows.is_empty()
        ));
    }
}
