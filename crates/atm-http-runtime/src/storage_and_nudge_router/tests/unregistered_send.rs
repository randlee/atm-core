use super::*;
use atm_core::protocol::{DirectDelivery, HarnessHookReport, LaunchKind, SessionState};
use atm_core::types::SessionId;

fn request(fixture: &Fixture, target: &str) -> WriteRequest {
    let mut request = write_request(fixture.home_dir.clone(), fixture.current_dir.clone());
    request.caller_identity = "unregistered".parse().unwrap();
    request.to = Some(target.parse().unwrap());
    request.unregistered_session_id = Some(SessionId::new("unregistered-session").unwrap());
    request
}

async fn send(fixture: &Fixture, request: WriteRequest) -> Result<ResponseEnvelope, Error> {
    fixture
        .router
        .dispatch(
            ApiRequest::new(RequestEnvelope::Write(Box::new(request))),
            AuthenticatedIngress::Local,
            RequestDeadline::after(Duration::from_secs(30)),
        )
        .await
        .map(atm_core::ApiResponse::into_inner)
}

#[tokio::test]
async fn lead_only_limit_and_registration_reset() {
    let mut fixture = fixture(true, None, None);
    fixture.router = fixture
        .router
        .clone()
        .with_local_host("fixture-host".parse().unwrap());
    seed_fixture_roster_with_members(
        &fixture.router.service_runtime.shared_roster_store_arc(),
        &"test-team".parse().unwrap(),
        &[atm_core::roles::ROLE_TEAM_LEAD, "recipient"],
    );
    let error = send(&fixture, request(&fixture, "recipient@test-team"))
        .await
        .unwrap_err();
    assert!(error.is(atm_error::ATM_UNREGISTERED_RECIPIENT_FORBIDDEN));
    let mut ordinary = write_request(fixture.home_dir.clone(), fixture.current_dir.clone());
    ordinary.unregistered_session_id = Some(SessionId::new("spoofed").unwrap());
    assert!(
        send(&fixture, ordinary)
            .await
            .unwrap_err()
            .is(atm_error::ATM_MESSAGE_VALIDATION_FAILED)
    );
    let mut task = request(&fixture, "team-lead@test-team");
    task.task_id = Some("T-1".parse().unwrap());
    assert!(
        send(&fixture, task)
            .await
            .unwrap_err()
            .is(atm_error::ATM_MESSAGE_VALIDATION_FAILED)
    );
    let mut ack = request(&fixture, "team-lead@test-team");
    ack.requires_ack = true;
    assert!(
        send(&fixture, ack)
            .await
            .unwrap_err()
            .is(atm_error::ATM_MESSAGE_VALIDATION_FAILED)
    );
    let mut reply = request(&fixture, "team-lead@test-team");
    reply.parent_message_id = Some("01J00000000000000000000000".parse().unwrap());
    assert!(
        send(&fixture, reply)
            .await
            .unwrap_err()
            .is(atm_error::ATM_MESSAGE_VALIDATION_FAILED)
    );
    let mut queued = request(&fixture, "team-lead@test-team");
    queued.nudge_mode = NudgeMode::Deferred;
    assert!(
        send(&fixture, queued)
            .await
            .unwrap_err()
            .is(atm_error::ATM_MESSAGE_VALIDATION_FAILED)
    );

    for index in 0..10 {
        let response = send(&fixture, request(&fixture, "team-lead@test-team"))
            .await
            .unwrap();
        let ResponseEnvelope::Send(SendResponseEnvelope::Sent(outcome)) = response else {
            panic!("expected sent outcome");
        };
        if index == 0 {
            let stored = fixture
                .message_store
                .load_message(&MessageKey::from(outcome.message_id))
                .unwrap()
                .unwrap();
            assert_eq!(stored.envelope.from.as_str(), "unregistered");
            assert!(
                stored
                    .envelope
                    .text
                    .starts_with("[unregistered session unregistered-session on fixture-host]\n")
            );
        }
    }
    assert!(
        send(&fixture, request(&fixture, "team-lead@test-team"))
            .await
            .unwrap_err()
            .is(atm_error::ATM_UNREGISTERED_LIMIT_REACHED)
    );
    let runtime = &fixture.router.service_runtime;
    let team = "test-team".parse().unwrap();
    let member = "recipient".parse().unwrap();
    let report = HarnessHookReport {
        harness: RosterHarness::ClaudeCode,
        session_id: SessionId::new("unregistered-session").unwrap(),
        launch: LaunchKind::Cli,
        pid: None,
        product: None,
    };
    let record = super::super::session_register::runtime_record(
        report,
        None,
        atm_core::types::IsoTimestamp::now(),
        SessionState::Running,
        DirectDelivery::default(),
    );
    assert_eq!(
        runtime
            .register_harness_session(&team, &member, record.clone())
            .unwrap(),
        (true, false)
    );
    assert!(
        runtime
            .reserve_unregistered_send(&record.session_id)
            .unwrap_err()
            .is(atm_error::ATM_IDENTITY_CONFLICT)
    );
    let mut ended = record.clone();
    ended.session_state = SessionState::Ended;
    runtime
        .report_harness_session(&team, &member, ended)
        .unwrap();
    runtime
        .reserve_unregistered_send(&record.session_id)
        .expect("registration cleared the old count");
}

#[test]
fn absent_host_sources_are_reported_as_unknown() {
    assert_eq!(
        super::super::unregistered_host(
            Some("configured".into()),
            Some("hostname".into()),
            Some("computer".into())
        ),
        "configured"
    );
    assert_eq!(
        super::super::unregistered_host(None, Some("hostname".into()), Some("computer".into())),
        "hostname"
    );
    assert_eq!(super::super::unregistered_host(None, None, None), "unknown");
    assert_eq!(
        super::super::unregistered_host(None, Some(String::new()), Some("computer".into())),
        "computer"
    );
}

#[tokio::test]
async fn failed_precommit_write_releases_the_reserved_slot() {
    let fixture = fixture(true, None, None);
    seed_fixture_roster_with_members(
        &fixture.router.service_runtime.shared_roster_store_arc(),
        &"test-team".parse().unwrap(),
        &[atm_core::roles::ROLE_TEAM_LEAD],
    );
    let mut invalid = request(&fixture, "team-lead@test-team");
    invalid.message_source = SendMessageSource::Inline(String::new());
    for _ in 0..11 {
        assert!(send(&fixture, invalid.clone()).await.is_err());
    }
    assert!(
        send(&fixture, request(&fixture, "team-lead@test-team"))
            .await
            .is_ok()
    );
}

#[test]
fn possibly_committed_reservations_consume_the_limit() {
    let fixture = fixture(true, None, None);
    let runtime = &fixture.router.service_runtime;
    let session = SessionId::new("uncertain-session").unwrap();
    for _ in 0..10 {
        // The write has crossed the commit boundary; its later outcome may be unknown.
        runtime.reserve_unregistered_send(&session).unwrap();
    }
    assert!(
        runtime
            .reserve_unregistered_send(&session)
            .unwrap_err()
            .is(atm_error::ATM_UNREGISTERED_LIMIT_REACHED)
    );
}

#[tokio::test]
async fn file_and_template_bodies_include_the_daemon_header() {
    let mut fixture = fixture_with_selector_and_template(
        true,
        None,
        None,
        Some(template_composer_for("template body")),
        |hook| Arc::new(FixedReceivedHookSelector { emitter: hook }),
    );
    fixture.router = fixture
        .router
        .clone()
        .with_local_host("fixture-host".parse().unwrap());
    seed_fixture_roster_with_members(
        &fixture.router.service_runtime.shared_roster_store_arc(),
        &"test-team".parse().unwrap(),
        &[atm_core::roles::ROLE_TEAM_LEAD],
    );
    let path = fixture.home_dir.join("message.txt");
    fs::write(&path, "file body").unwrap();
    let mut file = request(&fixture, "team-lead@test-team");
    file.message_source = SendMessageSource::File {
        path,
        message: None,
    };
    let mut template = request(&fixture, "team-lead@test-team");
    template.message_source = template_write_request(&fixture, "template body").message_source;
    for message in [file, template] {
        let response = send(&fixture, message).await.unwrap();
        let ResponseEnvelope::Send(SendResponseEnvelope::Sent(outcome)) = response else {
            panic!("expected sent outcome");
        };
        let stored = fixture
            .message_store
            .load_message(&MessageKey::from(outcome.message_id))
            .unwrap()
            .unwrap();
        assert!(
            stored
                .envelope
                .text
                .starts_with("[unregistered session unregistered-session on fixture-host]\n")
        );
    }
}

#[tokio::test]
async fn dry_runs_do_not_consume_the_session_limit() {
    let fixture = fixture(true, None, None);
    seed_fixture_roster_with_members(
        &fixture.router.service_runtime.shared_roster_store_arc(),
        &"test-team".parse().unwrap(),
        &[atm_core::roles::ROLE_TEAM_LEAD],
    );
    let mut dry_run = request(&fixture, "team-lead@test-team");
    dry_run.dry_run = true;
    for _ in 0..11 {
        assert!(send(&fixture, dry_run.clone()).await.is_ok());
    }
    assert!(
        send(&fixture, request(&fixture, "team-lead@test-team"))
            .await
            .is_ok()
    );
}

#[test]
fn unregistered_session_field_is_additive_on_the_wire() {
    let fixture = fixture(true, None, None);
    let ordinary = write_request(fixture.home_dir.clone(), fixture.current_dir.clone());
    let value = serde_json::to_value(&ordinary).unwrap();
    assert!(value.get("unregistered_session_id").is_none());
    let decoded: WriteRequest = serde_json::from_value(value).unwrap();
    assert!(decoded.unregistered_session_id.is_none());
    let unregistered = request(&fixture, "team-lead@test-team");
    let value = serde_json::to_value(&unregistered).unwrap();
    assert_eq!(value["unregistered_session_id"], "unregistered-session");
    assert!(value.get("activity_observation").is_none());
}
