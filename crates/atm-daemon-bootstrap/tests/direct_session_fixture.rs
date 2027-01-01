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
        hook: None,
        team: TEST_TEAM.parse().unwrap(),
        member: "claude-member".parse().unwrap(),
        pid: std::process::id(),
        observed_at: "2026-10-24T00:00:00Z".parse().unwrap(),
        activity: HeartbeatActivity::Idle,
        session_id: None,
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
            if reply.team == heartbeat.team && reply.member == heartbeat.member && reply.pid == heartbeat.pid));
    }
    let endpoint = fixture.endpoint().to_path_buf();
    timeout(HANG_GUARD, fixture.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(!endpoint.exists());
}
