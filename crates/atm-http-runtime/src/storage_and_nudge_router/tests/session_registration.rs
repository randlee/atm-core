use super::*;
use atm_core::boundary::{
    AsyncMessageReceivedHookEmitter, BuiltInPostSendDispatch, MailboxConsumptionObserver,
    MessageReceivedHookSelector,
};
use atm_core::protocol::{HarnessSessionAnnouncement, SessionRegisterRequest};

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
        identity: None,
        team: "test-team".parse().expect("team"),
        member: member.parse().expect("member"),
        harness_session_id: "test-session".to_owned(),
        announcement: HarnessSessionAnnouncement::ClaudeCode {
            socket_path: path.into(),
            cross_session_inbound: "accept".into(),
        },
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
    let entry = fixture
        .router
        .service_runtime
        .load_roster_member(&team, &member)
        .unwrap();
    let Some(atm_core::boundary::HarnessSessionRegistration::ClaudeCode {
        socket_path,
        registered_at,
        ..
    }) = entry.harness_session
    else {
        panic!("registered Claude session")
    };
    assert_eq!(socket_path, valid_path);
    assert!(
        serde_json::to_value(registered_at)
            .unwrap()
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
    assert_eq!(*observer.0.lock().unwrap(), vec![(team, member)]);
}

#[tokio::test]
async fn codex_registration_persists_the_thread() {
    let fixture = fixture(true, None, None);
    let request: SessionRegisterRequest = serde_json::from_value(serde_json::json!({
        "team": "test-team", "member": "recipient", "harness_session_id": "session",
        "announcement": {"harness": "codex_cli", "thread": "12345678-1234-1234-1234-123456789abc"}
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
    let Some(atm_core::boundary::HarnessSessionRegistration::CodexCli {
        thread,
        registered_at,
    }) = entry.harness_session
    else {
        panic!("registered Codex session")
    };
    assert_eq!(thread.as_str(), "12345678-1234-1234-1234-123456789abc");
    assert!(
        serde_json::to_value(registered_at)
            .unwrap()
            .as_str()
            .unwrap()
            .ends_with('Z')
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
        hook: None,
        team: team.clone(),
        member: recipient.clone(),
        pid: 42,
        observed_at: atm_core::types::IsoTimestamp::now(),
        activity: HeartbeatActivity::ActiveToolUse,
        session_id: None,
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
