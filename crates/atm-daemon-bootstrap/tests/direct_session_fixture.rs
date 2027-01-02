use atm_core::api::ApiRequest;
use atm_core::protocol::{
    HeartbeatActivity, RequestEnvelope, ResponseEnvelope, TeamMemberHeartbeatRequest,
};
use atm_core::test_support::{HANG_GUARD, TEST_TEAM};
use atm_daemon_bootstrap::test_support::{
    DirectSessionDaemonFixture, FixtureHarness, FixtureMember,
};
use tokio::time::timeout;

#[tokio::test]
async fn seeded_member_answers_a_heartbeat_at_the_real_endpoint() {
    let name = "claude-member".parse().unwrap();
    let fixture = timeout(
        HANG_GUARD,
        DirectSessionDaemonFixture::start(
            &[FixtureMember {
                name,
                harness: FixtureHarness::Claude,
            }],
            atm_core::DirectSessionConfig::parse("").unwrap(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let clients = [
        atm_http_runtime::preferred_local_client(fixture.endpoint(), HANG_GUARD).unwrap(),
        atm_http_runtime::loopback_tcp_client(fixture.endpoint(), HANG_GUARD).unwrap(),
    ];
    let heartbeat = TeamMemberHeartbeatRequest {
        observed_pid: None,
        report: Some(atm_core::protocol::HarnessHookReport {
            pid: Some(std::process::id()),
            session_id: atm_core::types::SessionId::new("fixture-session").unwrap(),
            harness: atm_core::boundary::RosterHarness::ClaudeCode,
            launch: atm_core::protocol::LaunchKind::App,
            product: None,
        }),
        team: Some(TEST_TEAM.parse().unwrap()),
        member: Some("claude-member".parse().unwrap()),
        observed_at: "2026-10-24T00:00:00Z".parse().unwrap(),
        activity: HeartbeatActivity::Idle,
    };
    for client in clients {
        let response = timeout(
            HANG_GUARD,
            client.execute(ApiRequest::new(RequestEnvelope::Heartbeat(
                heartbeat.clone(),
            ))),
        )
        .await
        .unwrap()
        .unwrap()
        .into_inner();
        assert!(matches!(response, ResponseEnvelope::Heartbeat(reply)
            if Some(&reply.team) == heartbeat.team.as_ref() && Some(&reply.member) == heartbeat.member.as_ref() && reply.pid == std::process::id()));
    }
    let endpoint = fixture.endpoint().to_path_buf();
    timeout(HANG_GUARD, fixture.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(!endpoint.exists());
}
