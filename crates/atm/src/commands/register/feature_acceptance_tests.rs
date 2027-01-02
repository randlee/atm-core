//! Real daemon-composition coverage using the command's explicit endpoint seam.
#[cfg(test)]
mod tests {
    use super::super::*;
    use atm_core::test_support::HANG_GUARD;

    use atm_core::api::ApiRequest;
    use atm_core::caller_context::CallerContext;
    use atm_core::protocol::{ResponseEnvelope, SendResponseEnvelope};
    use atm_core::send::{NudgeMode, SendMessageSource, WriteRequest};
    use atm_daemon_bootstrap::test_support::{
        DirectSessionDaemonFixture, FixtureHarness, FixtureMember,
    };

    const THREAD: &str = "12345678-1234-1234-1234-123456789abc";

    fn members(harness: FixtureHarness) -> Vec<FixtureMember> {
        vec![
            FixtureMember {
                name: "sender".parse().unwrap(),
                harness: FixtureHarness::Tmux,
            },
            FixtureMember {
                name: "recipient".parse().unwrap(),
                harness,
            },
        ]
    }

    async fn register(
        fixture: &DirectSessionDaemonFixture,
        harness: RegisterHarness,
        socket: Option<PathBuf>,
    ) {
        let caller = CallerContext {
            caller_identity: "recipient".parse().unwrap(),
            caller_team: "test-team".parse().unwrap(),
            caller_chat_id: None,
            activity_observation: None,
        };
        let request = build_registration(
            caller,
            socket,
            SessionStart {
                session_id: THREAD.to_owned(),
                cwd: Some(fixture.home().to_owned()),
            },
            None,
            harness,
        )
        .unwrap();
        let endpoint = DaemonLocalIpcEndpoint::new(fixture.endpoint().to_owned()).unwrap();
        RegisterCommand::run_with_endpoint(Ok(endpoint), request)
            .await
            .unwrap();
    }

    async fn send(fixture: &DirectSessionDaemonFixture) -> String {
        let client =
            atm_http_runtime::preferred_local_client(fixture.endpoint(), HANG_GUARD).unwrap();
        let request = WriteRequest::new(
            fixture.home().into(),
            fixture.home().into(),
            "sender".parse().unwrap(),
            "recipient@test-team",
            "test-team".parse().unwrap(),
            SendMessageSource::Inline("hello direct".to_owned()),
            None,
            false,
            None,
            false,
        )
        .unwrap()
        .with_nudge_mode(NudgeMode::Immediate);
        let response = client
            .execute(ApiRequest::Write(Box::new(request)))
            .await
            .unwrap()
            .into_inner();
        let ResponseEnvelope::Send(SendResponseEnvelope::Sent(sent)) = response else {
            panic!("expected sent response: {response:?}")
        };
        sent.message_id.to_string()
    }

    fn expected_nudge(message_id: &str) -> String {
        format!(
            "<atm from=\"sender\" message-id=\"{message_id}\">\n  <action>atm read --message-id {message_id}</action>\n  <description>hello direct</description>\n  <action>execute the assigned task</action>\n  <when idle=\"immediate\" busy=\"after-current-task\"/>\n  <console announce=\"concise\" pause=\"false\"/>\n</atm>"
        )
    }

    #[cfg(all(test, unix))]
    #[tokio::test]
    async fn claude_accept_receives_the_exact_socket_message() {
        tokio::time::timeout(
            HANG_GUARD,
            claude_accept_receives_the_exact_socket_message_body(),
        )
        .await
        .expect("claude_accept_receives_the_exact_socket_message hung");
    }

    #[cfg(unix)]
    async fn claude_accept_receives_the_exact_socket_message_body() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let direct = atm_core::DirectSessionConfig::parse("").unwrap();
        assert!(direct.claude_socket_enabled && direct.codex_queue_enabled);
        let fixture = DirectSessionDaemonFixture::start(&members(FixtureHarness::Claude), direct)
            .await
            .unwrap();
        std::fs::create_dir_all(fixture.home().join(".claude")).unwrap();
        std::fs::write(
            fixture.home().join(".claude/settings.json"),
            r#"{"crossSessionInbound":"accept"}"#,
        )
        .unwrap();
        let path = fixture.home().join(format!("{}.sock", std::process::id()));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        register(&fixture, RegisterHarness::Claude, Some(path)).await;
        let (id, line) = tokio::join!(send(&fixture), async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            line
        });
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({"type":"user", "message":{"role":"user", "content":expected_nudge(&id)}})
        );
        fixture.shutdown().await.unwrap();
    }

    #[cfg(all(test, unix))]
    #[tokio::test]
    async fn claude_non_accept_uses_the_fallback_and_sends_no_socket_bytes() {
        tokio::time::timeout(
            HANG_GUARD,
            claude_non_accept_uses_the_fallback_and_sends_no_socket_bytes_body(),
        )
        .await
        .expect("claude_non_accept_uses_the_fallback_and_sends_no_socket_bytes hung");
    }

    #[cfg(unix)]
    async fn claude_non_accept_uses_the_fallback_and_sends_no_socket_bytes_body() {
        let fixture = DirectSessionDaemonFixture::start(
            &members(FixtureHarness::Claude),
            atm_core::DirectSessionConfig::parse("").unwrap(),
        )
        .await
        .unwrap();
        std::fs::create_dir_all(fixture.home().join(".claude")).unwrap();
        std::fs::write(
            fixture.home().join(".claude/settings.json"),
            r#"{"crossSessionInbound":"deny"}"#,
        )
        .unwrap();
        let path = fixture.home().join(format!("{}.sock", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        register(&fixture, RegisterHarness::Claude, Some(path)).await;
        let client =
            atm_http_runtime::preferred_local_client(fixture.endpoint(), HANG_GUARD).unwrap();
        let query = atm_core::doctor::DoctorQuery {
            home_dir: fixture.home().into(),
            current_dir: fixture.home().into(),
            team_override: Some("test-team".parse().unwrap()),
            ..Default::default()
        };
        let report = client
            .execute(ApiRequest::Doctor(query))
            .await
            .unwrap()
            .into_inner();
        assert!(
            matches!(report, ResponseEnvelope::Doctor(report) if report.findings.iter().any(|finding| finding.code == atm_error::ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT))
        );
        let id = send(&fixture).await;
        let calls = format!("{:?}", fixture.herdr_calls());
        assert!(calls.contains("Prompt"), "fallback must prompt: {calls}");
        assert!(
            calls.contains(&format!("{:?}", expected_nudge(&id))),
            "fallback must contain the exact nudge: {calls}"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        fixture.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn codex_registration_reaches_the_configured_binary_with_exact_args() {
        tokio::time::timeout(
            HANG_GUARD,
            codex_registration_reaches_the_configured_binary_with_exact_args_body(),
        )
        .await
        .expect("codex_registration_reaches_the_configured_binary_with_exact_args hung");
    }

    async fn codex_registration_reaches_the_configured_binary_with_exact_args_body() {
        let binary = atm_daemon_bootstrap::test_support::fake_codex_binary().unwrap();
        let record_dir = tempfile::tempdir().unwrap();
        let record = record_dir.path().join("args.jsonl");
        let config_path = record_dir.path().join(".atm.toml");
        let quoted = serde_json::to_string(binary.to_str().unwrap()).unwrap();
        std::fs::write(&config_path, format!("[codex]\nbinary_path = {quoted}\n")).unwrap();
        let direct =
            atm_core::DirectSessionConfig::parse(&std::fs::read_to_string(config_path).unwrap())
                .unwrap();
        let env = vec![
            ("FAKE_CODEX_MODE".into(), "ok".into()),
            ("FAKE_CODEX_RECORD".into(), record.as_os_str().to_owned()),
        ];
        let fixture = DirectSessionDaemonFixture::start_with_codex_env(
            &members(FixtureHarness::Codex),
            direct,
            env,
        )
        .await
        .unwrap();
        register(&fixture, RegisterHarness::Codex, None).await;
        let id = send(&fixture).await;
        let args: Vec<String> =
            serde_json::from_str(std::fs::read_to_string(record).unwrap().trim()).unwrap();
        assert_eq!(
            args,
            [
                "queue",
                "--thread",
                THREAD,
                &format!("--message={}", expected_nudge(&id))
            ]
        );
        fixture.shutdown().await.unwrap();
    }
}
