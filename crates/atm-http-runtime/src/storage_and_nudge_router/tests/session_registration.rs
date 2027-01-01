use super::*;
use atm_core::boundary::{
    AsyncMessageReceivedHookEmitter, BuiltInPostSendDispatch, MailboxConsumptionObserver,
    MessageReceivedHookSelector,
};
use atm_core::protocol::{HarnessHookReport, LaunchKind, SessionRegisterRequest};

#[derive(Default)]
struct RecordingObserver(Mutex<Vec<(TeamName, AgentName)>>);
impl atm_core::boundary::sealed::Sealed for RecordingObserver {}
impl MailboxConsumptionObserver for RecordingObserver {
    fn member_consumed(&self, team: &TeamName, member: &AgentName) {
        self.0
            .lock()
            .expect("observer lock")
            .push((team.clone(), member.clone()));
    }
}
impl MessageReceivedHookSelector for RecordingObserver {
    fn select_emitter(
        &self,
        _: &BuiltInPostSendDispatch,
    ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
        None
    }
    fn mailbox_consumption_observer(&self) -> Option<&dyn MailboxConsumptionObserver> {
        Some(self)
    }
}

fn request(member: &str, path: &str) -> SessionRegisterRequest {
    SessionRegisterRequest {
        team: "test-team".parse().unwrap(),
        member: member.parse().unwrap(),
        report: HarnessHookReport {
            harness: atm_core::boundary::RosterHarness::ClaudeCode,
            session_id: atm_core::types::SessionId::new("test-session").unwrap(),
            launch: LaunchKind::Cli,
            pid: None,
            product: None,
        },
        claude_socket: Some(path.into()),
        cross_session_inbound: Some("accept".into()),
    }
}

async fn register(
    router: &StorageAndNudgeRouter,
    request: SessionRegisterRequest,
    ingress: AuthenticatedIngress,
) -> Result<ResponseEnvelope, Error> {
    tokio::time::timeout(
        Duration::from_secs(10),
        router.dispatch(
            ApiRequest::SessionRegister(request),
            ingress,
            RequestDeadline::after(Duration::from_secs(10)),
        ),
    )
    .await
    .expect("registration deadline")
    .map(atm_core::ApiResponse::into_inner)
}

#[tokio::test]
async fn registration_is_local_validated_and_updates_the_canonical_roster() {
    let mut fixture = fixture(true, None, None);
    let observer = Arc::new(RecordingObserver::default());
    fixture.router.received_hook_selector = observer.clone();
    let store = fixture.router.service_runtime.shared_roster_store_arc();
    let team: TeamName = "test-team".parse().unwrap();
    let mut roster = store.load_roster(&team).unwrap();
    let recipient = roster
        .members
        .iter_mut()
        .find(|entry| entry.agent_name.as_str() == "recipient")
        .unwrap();
    recipient
        .metadata_json
        .insert("alias".into(), serde_json::json!("alias-recipient"));
    store.save_roster(&roster).unwrap();

    let socket_root = tempfile::tempdir().unwrap();
    let valid_path = socket_root.path().join("123.sock");
    for path in [
        PathBuf::from("relative/123.sock"),
        socket_root.path().join("..").join("123.sock"),
        socket_root.path().join("not-a-pid.sock"),
    ] {
        let error = register(
            &fixture.router,
            request("recipient", path.to_str().unwrap()),
            AuthenticatedIngress::Local,
        )
        .await
        .expect_err("invalid socket");
        assert!(error.is(atm_error::ATM_SESSION_REGISTER_INVALID_ARGUMENT));
    }
    let error = register(
        &fixture.router,
        request("recipient", valid_path.to_str().unwrap()),
        AuthenticatedIngress::Peer,
    )
    .await
    .expect_err("peer ingress");
    assert!(error.is(atm_error::ATM_SESSION_REGISTER_LOCAL_ONLY));
    let error = register(
        &fixture.router,
        request("unknown", valid_path.to_str().unwrap()),
        AuthenticatedIngress::Local,
    )
    .await
    .expect_err("unknown member");
    assert!(error.is(atm_error::ATM_SESSION_REGISTER_INVALID_ARGUMENT));
    assert!(observer.0.lock().unwrap().is_empty());
    assert!(
        matches!(register(&fixture.router, request("alias-recipient", valid_path.to_str().unwrap()), AuthenticatedIngress::Local).await.unwrap(), ResponseEnvelope::SessionRegister(response) if response.stored)
    );
    let member: AgentName = "recipient".parse().unwrap();
    let record = fixture
        .router
        .service_runtime
        .roster_ephemeral_state(&team, &member)
        .unwrap()
        .runtime;
    let session = record.harness_sessions.primary().unwrap();
    assert_eq!(session.delivery.claude_socket.as_ref(), Some(&valid_path));
    assert!(
        serde_json::to_value(session.observed_at)
            .unwrap()
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
    assert_eq!(*observer.0.lock().unwrap(), vec![(team, member)]);
}

#[tokio::test]
async fn codex_app_persists_the_thread_and_resolves_only_while_running() {
    let fixture = fixture(true, None, None);
    let request: SessionRegisterRequest = serde_json::from_value(serde_json::json!({
        "team": "test-team", "member": "recipient",
        "report": {"harness": "codex-cli", "launch": "app", "session_id": "12345678-1234-1234-1234-123456789abc"}
    }))
    .unwrap();
    assert!(
        matches!(register(&fixture.router, request, AuthenticatedIngress::Local).await.unwrap(),
        ResponseEnvelope::SessionRegister(response) if response.stored)
    );
    let entry = fixture
        .router
        .service_runtime
        .load_roster_member(&"test-team".parse().unwrap(), &"recipient".parse().unwrap())
        .unwrap();
    let conflict = SessionRegisterRequest {
        team: "test-team".parse().unwrap(),
        member: "sender".parse().unwrap(),
        report: HarnessHookReport {
            harness: atm_core::boundary::RosterHarness::CodexCli,
            session_id: atm_core::types::SessionId::new("12345678-1234-1234-1234-123456789abc")
                .unwrap(),
            launch: LaunchKind::App,
            pid: None,
            product: None,
        },
        claude_socket: None,
        cross_session_inbound: None,
    };
    let error = register(&fixture.router, conflict, AuthenticatedIngress::Local)
        .await
        .unwrap_err();
    assert!(error.is(atm_error::ATM_IDENTITY_CONFLICT));
    let message = atm_error::render(&error);
    assert!(message.contains("sender@test-team") && message.contains("recipient@test-team"));
    let binding = entry.harness_session.unwrap();
    assert_eq!(binding.harness, atm_core::boundary::RosterHarness::CodexCli);
    assert_eq!(
        binding.session_id.as_ref(),
        "12345678-1234-1234-1234-123456789abc"
    );

    let resolve = ApiRequest::SessionResolve(binding.session_id.clone());
    let peer = fixture
        .router
        .dispatch(
            resolve.clone(),
            AuthenticatedIngress::Peer,
            RequestDeadline::after(Duration::from_secs(10)),
        )
        .await;
    assert!(peer.is_err(), "session resolution is local only");
    assert!(matches!(dispatch(&fixture.router, resolve).await,
        ResponseEnvelope::SessionResolve(response) if response.member.as_str() == "recipient"));

    let reopened = open_sqlite_boundary(&fixture.database_path)
        .unwrap()
        .service_runtime;
    let error = reopened
        .session_owner(&binding.session_id, false)
        .unwrap_err();
    assert!(error.is(atm_error::ATM_IDENTITY_UNAVAILABLE));
    assert_eq!(
        reopened
            .session_owner(&binding.session_id, true)
            .unwrap()
            .member
            .as_str(),
        "recipient"
    );
    let request = TeamMemberHeartbeatRequest {
        observed_pid: None,
        team: None,
        member: None,
        observed_at: "2030-01-01T00:00:00Z".parse().unwrap(),
        activity: HeartbeatActivity::ActiveToolUse,
        report: Some(HarnessHookReport {
            pid: None,
            session_id: binding.session_id.clone(),
            harness: binding.harness,
            launch: atm_core::protocol::LaunchKind::App,
            product: None,
        }),
    };
    super::super::apply_heartbeat(&reopened, None, request).unwrap();
    assert_eq!(
        reopened
            .session_owner(&binding.session_id, false)
            .unwrap()
            .member
            .as_str(),
        "recipient"
    );
}

#[test]
fn session_owner_checks_cli_processes_and_accepts_app_sessions() {
    use atm_core::process::ProcessIdentity;
    use atm_core::test_support::{
        FixedProcessProbe,
        contract::{
            HarnessIdentity,
            HarnessProcessStatus::{Alive, Gone, Unknown},
            SessionState,
        },
    };
    use atm_core::types::SessionId;

    let fixture = fixture(true, None, None);
    let team = "test-team".parse().unwrap();
    let member: AgentName = "recipient".parse().unwrap();
    let process = ProcessIdentity {
        name: "claude".into(),
        started_at: 42,
        parent: None,
    };
    let with_probe = |presence, identity| {
        fixture
            .router
            .service_runtime
            .clone()
            .with_process_probe(Arc::new(FixedProcessProbe { presence, identity }))
    };
    let runtime = with_probe(Alive, Some(process.clone()));
    let at = "2030-01-01T00:00:00Z".parse().unwrap();
    let mut report = HarnessIdentity {
        harness: atm_core::boundary::RosterHarness::ClaudeCode,
        pid: Some(47),
        process_name: None,
        process_started_at: None,
        session_id: SessionId::new("cli-test-session").unwrap(),
        session_state: SessionState::Running,
        launch: LaunchKind::Cli,
        product: None,
        host: None,
        observed_at: at,
        changed_at: at,
        delivery: Default::default(),
    };
    runtime
        .report_harness_session(&team, &member, report.clone())
        .unwrap();
    for probe in [runtime.clone(), with_probe(Unknown, None)] {
        assert_eq!(
            probe
                .session_owner(&report.session_id, false)
                .unwrap()
                .member,
            member
        );
    }

    let reused = ProcessIdentity {
        started_at: 43,
        ..process
    };
    let gone = with_probe(Gone, None);
    for probe in [&gone, &with_probe(Alive, Some(reused))] {
        assert!(
            probe
                .session_owner(&report.session_id, false)
                .unwrap_err()
                .is(atm_error::ATM_IDENTITY_UNAVAILABLE)
        );
    }

    report.launch = LaunchKind::App;
    report.pid = Some(48);
    report.session_id = SessionId::new("app-test-session").unwrap();
    runtime
        .report_harness_session(&team, &member, report.clone())
        .unwrap();
    assert_eq!(
        gone.session_owner(&report.session_id, false)
            .unwrap()
            .member,
        member
    );
}

async fn dispatch(router: &StorageAndNudgeRouter, request: ApiRequest) -> ResponseEnvelope {
    tokio::time::timeout(
        Duration::from_secs(10),
        router.dispatch(
            request,
            AuthenticatedIngress::Local,
            RequestDeadline::after(Duration::from_secs(10)),
        ),
    )
    .await
    .expect("dispatch deadline")
    .expect("dispatch succeeds")
    .into_inner()
}

#[tokio::test]
async fn consumption_observer_sees_own_read_ack_and_not_heartbeat_or_cross_read() {
    let mut fixture = fixture(true, None, None);
    let observer = Arc::new(RecordingObserver::default());
    fixture.router.received_hook_selector = observer.clone();
    let mut write = write_request(fixture.home_dir.clone(), fixture.current_dir.clone());
    write.requires_ack = true;
    let ResponseEnvelope::Send(SendResponseEnvelope::Sent(sent)) =
        dispatch(&fixture.router, ApiRequest::Write(Box::new(write))).await
    else {
        panic!("sent response")
    };
    let assembly = open_sqlite_boundary(&fixture.database_path).expect("open mailbox runtime");
    let runtime = assembly
        .async_mailbox_runtime
        .with_state_handoff(HandoffConfig::default())
        .expect("state handoff");
    let router = fixture
        .router
        .clone()
        .with_async_mailbox_runtime(Arc::new(runtime));
    let team: TeamName = "test-team".parse().unwrap();
    let recipient: AgentName = "recipient".parse().unwrap();
    let observation = atm_core::caller_context::ActivityObservation {
        team: team.clone(),
        member: recipient.clone(),
        session_id: None,
        pid: None,
    };
    let query =
        |target: Option<&str>,
         observation: Option<atm_core::caller_context::ActivityObservation>| {
            atm_core::read::ReadQuery::new(
                fixture.home_dir.clone(),
                fixture.current_dir.clone(),
                recipient.clone(),
                target,
                team.clone(),
                atm_core::types::ReadSelection::All,
                false,
                true,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .expect("read query")
            .with_activity_observation(observation)
        };
    dispatch(
        &router,
        ApiRequest::Receive(query(None, Some(observation.clone()))),
    )
    .await;
    assert_eq!(
        *observer.0.lock().unwrap(),
        vec![(team.clone(), recipient.clone())]
    );
    observer.0.lock().unwrap().clear();
    let cross_read = tokio::time::timeout(
        Duration::from_secs(10),
        router.dispatch(
            ApiRequest::Receive(query(Some("sender@test-team"), Some(observation.clone()))),
            AuthenticatedIngress::Local,
            RequestDeadline::after(Duration::from_secs(10)),
        ),
    )
    .await
    .expect("cross-read deadline")
    .expect_err("cross-member read is rejected");
    assert!(cross_read.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
    dispatch(&router, ApiRequest::Receive(query(None, None))).await;
    let heartbeat = TeamMemberHeartbeatRequest {
        observed_pid: None,
        report: None,
        team: Some(team.clone()),
        member: Some(recipient.clone()),

        observed_at: atm_core::types::IsoTimestamp::now(),
        activity: HeartbeatActivity::ActiveToolUse,
    };
    dispatch(&router, ApiRequest::Heartbeat(heartbeat)).await;
    assert!(observer.0.lock().unwrap().is_empty());
    let ack = atm_core::ack::AckRequest {
        home_dir: fixture.home_dir.clone(),
        current_dir: fixture.current_dir.clone(),
        caller_identity: recipient.clone(),
        caller_chat_id: None,
        caller_team: team.clone(),
        activity_observation: Some(observation),
        message_id: sent.message_id,
        reply_body: "received".into(),
    }
    .into_write_request();
    assert!(matches!(
        dispatch(&router, ApiRequest::Write(Box::new(ack))).await,
        ResponseEnvelope::Send(SendResponseEnvelope::Acknowledged(_))
    ));
    assert_eq!(*observer.0.lock().unwrap(), vec![(team, recipient)]);
}

#[tokio::test]
async fn ancestry_observations_confirm_or_mismatch_without_replacing_the_registered_pid() {
    let fixture = fixture(true, None, None);
    let runtime = &fixture.router.service_runtime;
    let v118: TeamMemberHeartbeatRequest = serde_json::from_value(serde_json::json!({
        "team": "test-team", "member": "recipient", "pid": 999, "session_id": "v118",
        "observed_at": "2027-01-01T00:00:00Z", "activity": "idle",
    }))
    .unwrap();
    let team = v118.team.clone().unwrap();
    let member = v118.member.clone().unwrap();
    assert!(
        matches!(dispatch(&fixture.router, ApiRequest::Heartbeat(v118.clone())).await,
        ResponseEnvelope::Heartbeat(response) if response.pid == 0 && response.session_id.is_none())
    );
    let member_state = || {
        runtime
            .roster_ephemeral_state(&team, &member)
            .unwrap()
            .runtime
    };
    assert!(member_state().caller_pid_observation.is_none());

    let observed_at = "2027-01-01T00:00:01Z".parse().unwrap();
    let report = HarnessHookReport {
        harness: atm_core::boundary::RosterHarness::ClaudeCode,
        launch: LaunchKind::App,
        session_id: atm_core::types::SessionId::new("app-session").unwrap(),
        pid: Some(421),
        product: None,
    };
    runtime
        .register_harness_session(
            &team,
            &member,
            super::super::session_register::runtime_record(
                report.clone(),
                None,
                observed_at,
                atm_core::protocol::SessionState::Running,
                Default::default(),
            ),
        )
        .unwrap();
    let mismatch = TeamMemberHeartbeatRequest {
        observed_pid: Some(987),
        observed_at: "2027-01-01T00:00:02Z".parse().unwrap(),
        ..v118.clone()
    };
    assert!(
        matches!(dispatch(&fixture.router, ApiRequest::Heartbeat(mismatch)).await,
        ResponseEnvelope::Heartbeat(response) if response.pid == 421)
    );
    let state = member_state();
    assert_eq!(state.caller_pid_observation.unwrap().pid, Some(987));
    assert_eq!(
        state.harness_sessions.primary().unwrap().observed_at,
        observed_at
    );
    let snapshot = fixture
        .router
        .runtime_health
        .snapshot_with_member_observations(&team, &[(member.clone(), state)]);
    assert_eq!(snapshot.members[0].pid_confirmed(), Some(false));
    assert!(
        atm_core::doctor::runtime_condition_findings(&snapshot)
            .iter()
            .any(
                |finding| finding.code == atm_error::ATM_WARNING_IDENTITY_DRIFT
                    && finding.message.contains("observed 987")
            )
    );

    let at = "2027-01-01T00:00:03Z".parse().unwrap();
    dispatch(
        &fixture.router,
        ApiRequest::Heartbeat(TeamMemberHeartbeatRequest {
            observed_pid: Some(421),
            observed_at: at,
            ..v118
        }),
    )
    .await;
    let state = member_state();
    assert_eq!(state.caller_pid_observation.unwrap().pid, Some(421));
    assert_eq!(state.harness_sessions.primary().unwrap().observed_at, at);
}
