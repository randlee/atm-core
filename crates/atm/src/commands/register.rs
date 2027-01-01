use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use atm_core::api::{ApiRequest, DaemonApiClient};
use atm_core::caller_context::resolve_cli_mutation_caller_context;
use atm_core::protocol::{
    CLI_SCHEMA_VERSION, CompatibilityPreflight, CompatibilityVerdict, HarnessSessionAnnouncement,
    HttpApiVersion, ReleaseVersion, RequestEnvelope, ResponseEnvelope, SessionRegisterRequest,
};
use atm_daemon_client::{DaemonLocalIpcEndpoint, resolve_daemon_local_ipc_endpoint};
use atm_http_runtime::SAME_HOST_REQUEST_DEADLINE;
use clap::{Args, ValueEnum};
use serde::Deserialize;

use crate::observability::CliObservability;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RegisterHarness {
    Claude,
    Codex,
}

/// Register the current harness session for direct delivery.
#[derive(Debug, Args)]
pub struct RegisterCommand {
    /// Harness that owns this session.
    #[arg(long, value_enum)]
    harness: RegisterHarness,
}

#[derive(Deserialize)]
struct SessionStart {
    session_id: String,
    cwd: Option<PathBuf>,
}

fn read_claude_socket() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CODE_MESSAGING_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn cross_session_inbound(
    override_value: Option<&str>,
    project_dir: &Path,
    atm_home: &Path,
) -> String {
    if let Some(value) = override_value {
        return value.to_owned();
    }
    for path in [
        project_dir.join(".claude/settings.local.json"),
        project_dir.join(".claude/settings.json"),
        atm_home.join(".claude/settings.json"),
    ] {
        let contents = match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "cannot read Claude settings");
                continue;
            }
        };
        match serde_json::from_str::<serde_json::Value>(&contents) {
            Ok(value) => {
                if let Some(value) = value
                    .get("crossSessionInbound")
                    .and_then(|value| value.as_str())
                {
                    return value.to_owned();
                }
            }
            Err(error) => tracing::warn!(path = %path.display(), %error, "invalid Claude settings"),
        }
    }
    String::new()
}

fn prepare_registration(
    harness: RegisterHarness,
    caller: atm_core::caller_context::CallerContext,
    socket: Option<PathBuf>,
    input: &str,
    home: &Path,
) -> Result<SessionRegisterRequest> {
    let session: SessionStart = serde_json::from_str(input)?;
    let project = match session.cwd {
        Some(cwd) => cwd,
        None => std::env::current_dir()?,
    };
    let announcement = match (harness, socket) {
        (RegisterHarness::Claude, Some(socket_path)) => HarnessSessionAnnouncement::ClaudeCode {
            socket_path,
            cross_session_inbound: cross_session_inbound(None, &project, home),
        },
        (RegisterHarness::Codex, _) => HarnessSessionAnnouncement::CodexCli {
            thread: atm_storage::contract::CodexThreadId::parse(&session.session_id)?,
        },
        (RegisterHarness::Claude, None) => {
            return Err(
                atm_error::atm_session_register_invalid_argument("missing Claude socket").into(),
            );
        }
    };
    Ok(SessionRegisterRequest {
        team: caller.caller_team,
        member: caller.caller_identity,
        harness_session_id: session.session_id,
        announcement,
    })
}

impl RegisterCommand {
    pub async fn run(self, observability: &CliObservability) -> Result<()> {
        let caller = resolve_cli_mutation_caller_context(None)?;
        if caller.caller_chat_id.is_some() {
            tracing::info!("register ignores chat identity and uses the base member");
        }
        let socket = match self.harness {
            RegisterHarness::Claude => match read_claude_socket() {
                Some(socket) => Some(socket),
                None => return Ok(()),
            },
            RegisterHarness::Codex => None,
        };
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input)?;
        let home = atm_core::home::atm_home()?;
        let request = prepare_registration(self.harness, caller, socket, &input, &home)?;
        Self::run_with_endpoint(resolve_daemon_local_ipc_endpoint(), request, observability).await
    }

    async fn run_with_endpoint(
        endpoint: Result<DaemonLocalIpcEndpoint, sc_error::Error>,
        request: SessionRegisterRequest,
        _observability: &CliObservability,
    ) -> Result<()> {
        let endpoint = endpoint?;
        let client = atm_http_runtime::preferred_local_client(
            endpoint.as_ref(),
            SAME_HOST_REQUEST_DEADLINE,
        )?;
        Self::dispatch_registration(client.as_ref(), request).await
    }

    async fn dispatch_registration(
        client: &dyn DaemonApiClient,
        request: SessionRegisterRequest,
    ) -> Result<()> {
        let preflight = CompatibilityPreflight {
            client_release: ReleaseVersion::current(),
            cli_schema_version: CLI_SCHEMA_VERSION,
            http_api_version: HttpApiVersion::current(),
        };
        let response = client
            .execute(ApiRequest::new(RequestEnvelope::CompatibilityPreflight(
                preflight,
            )))
            .await?
            .into_inner();
        match response {
            ResponseEnvelope::CompatibilityVerdict(CompatibilityVerdict::Compatible {
                daemon_http_api_version,
                ..
            }) => {
                if daemon_http_api_version < HttpApiVersion::parse("1.19.0")? {
                    eprintln!(
                        "ATM session registration requires daemon HTTP API 1.19.0; skipping for {daemon_http_api_version}"
                    );
                    return Ok(());
                }
            }
            ResponseEnvelope::CompatibilityVerdict(verdict) => {
                super::send::require_daemon_api(
                    &verdict,
                    HttpApiVersion::parse("1.19.0")?,
                    "session registration",
                )?;
            }
            ResponseEnvelope::Error(error) => return Err(error.into()),
            other => {
                return Err(anyhow::anyhow!(
                    "unexpected compatibility response: {other:?}"
                ));
            }
        }
        let member = request.member.clone();
        match client
            .execute(ApiRequest::new(RequestEnvelope::SessionRegister(request)))
            .await?
            .into_inner()
        {
            ResponseEnvelope::SessionRegister(response) => {
                if !response.stored {
                    eprintln!("ATM session registration was not stored for {member}");
                }
                Ok(())
            }
            ResponseEnvelope::Error(error) => Err(error.into()),
            other => Err(anyhow::anyhow!(
                "unexpected session registration response: {other:?}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn settings_resolution_obeys_precedence_and_handles_bad_files() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let home = root.path().join("home");
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let global = home.join(".claude/settings.json");
        let shared = project.join(".claude/settings.json");
        let local = project.join(".claude/settings.local.json");
        assert_eq!(cross_session_inbound(None, &project, &home), "");
        std::fs::write(&global, r#"{"crossSessionInbound":"global"}"#).unwrap();
        assert_eq!(cross_session_inbound(None, &project, &home), "global");
        std::fs::write(&shared, r#"{"crossSessionInbound":"shared"}"#).unwrap();
        assert_eq!(cross_session_inbound(None, &project, &home), "shared");
        std::fs::write(&local, r#"{"crossSessionInbound":" local "}"#).unwrap();
        assert_eq!(cross_session_inbound(None, &project, &home), " local ");
        assert_eq!(
            cross_session_inbound(Some("override"), &project, &home),
            "override"
        );
        std::fs::write(&local, "invalid json").unwrap();
        assert_eq!(cross_session_inbound(None, &project, &home), "shared");
        std::fs::write(&shared, "{}").unwrap();
        std::fs::write(&global, "invalid json").unwrap();
        assert_eq!(cross_session_inbound(None, &project, &home), "");
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn missing_context_fails_even_without_socket_and_valid_context_noops() {
        use atm_core::test_support::EnvGuard;
        use std::time::Duration;
        for (identity, team, expected_code) in [
            (
                None,
                Some("test-team"),
                Some(atm_error::ATM_IDENTITY_UNAVAILABLE),
            ),
            (Some("member"), None, Some(atm_error::ATM_TEAM_UNAVAILABLE)),
            (Some("member"), Some("test-team"), None),
        ] {
            let _env = EnvGuard::set_many([
                ("ATM_IDENTITY", identity),
                ("ATM_TEAM", team),
                ("ATM_CHAT_ID", None),
                ("CLAUDE_CODE_MESSAGING_SOCKET", None),
            ]);
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                RegisterCommand {
                    harness: RegisterHarness::Claude,
                }
                .run(&CliObservability::fallback()),
            )
            .await
            .unwrap();
            if let Some(code) = expected_code {
                assert!(
                    result
                        .unwrap_err()
                        .downcast_ref::<sc_error::Error>()
                        .unwrap()
                        .is(code)
                );
            } else {
                result.unwrap();
            }
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn ambient_chat_qualifiers_do_not_change_registered_member() {
        use atm_core::test_support::EnvGuard;
        let root = tempfile::tempdir().unwrap();
        for (identity, chat) in [("member:embedded", None), ("member", Some("ambient"))] {
            let _env = EnvGuard::set_many([
                ("ATM_IDENTITY", Some(identity)),
                ("ATM_TEAM", Some("test-team")),
                ("ATM_CHAT_ID", chat),
            ]);
            let caller = resolve_cli_mutation_caller_context(None).unwrap();
            assert!(caller.caller_chat_id.is_some());
            let request = prepare_registration(
                RegisterHarness::Codex,
                caller,
                None,
                r#"{"session_id":"12345678-1234-1234-1234-123456789abc"}"#,
                root.path(),
            )
            .unwrap();
            assert_eq!(request.member.as_str(), "member");
        }
    }

    #[tokio::test]
    async fn old_daemon_skips_registration_and_current_daemon_receives_it() {
        use atm_core::transport::testing::FakeClientTransport;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        for version in ["1.18.0", "1.19.0"] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let recorded = seen.clone();
            let version = version.to_owned();
            let daemon_version = version.clone();
            let transport = FakeClientTransport::new(move |request| {
                recorded.lock().unwrap().push(match &request {
                    RequestEnvelope::CompatibilityPreflight(_) => "compatibility",
                    RequestEnvelope::SessionRegister(_) => "register",
                    _ => panic!("unexpected request"),
                });
                Ok(match request {
                    RequestEnvelope::CompatibilityPreflight(_) => {
                        ResponseEnvelope::CompatibilityVerdict(CompatibilityVerdict::Compatible {
                            daemon_release: ReleaseVersion::current(),
                            daemon_schema_version: CLI_SCHEMA_VERSION,
                            daemon_http_api_version: HttpApiVersion::parse(&daemon_version)
                                .unwrap(),
                        })
                    }
                    RequestEnvelope::SessionRegister(_) => ResponseEnvelope::SessionRegister(
                        atm_core::protocol::SessionRegisterResponse { stored: true },
                    ),
                    _ => unreachable!(),
                })
            });
            let request = SessionRegisterRequest {
                team: "test-team".parse().unwrap(),
                member: "member".parse().unwrap(),
                harness_session_id: "id".to_owned(),
                announcement: HarnessSessionAnnouncement::CodexCli {
                    thread: atm_storage::contract::CodexThreadId::parse(
                        "12345678-1234-1234-1234-123456789abc",
                    )
                    .unwrap(),
                },
            };
            tokio::time::timeout(
                Duration::from_secs(5),
                RegisterCommand::dispatch_registration(&transport, request),
            )
            .await
            .unwrap()
            .unwrap();
            let expected: &[&str] = if version == "1.18.0" {
                &["compatibility"]
            } else {
                &["compatibility", "register"]
            };
            assert_eq!(seen.lock().unwrap().as_slice(), expected);
        }
    }

    #[test]
    fn cli_accepts_only_harness_and_rejects_identity_overrides() {
        assert!(
            crate::commands::Cli::try_parse_from(["atm", "register", "--harness", "claude"])
                .is_ok()
        );
        assert!(
            crate::commands::Cli::try_parse_from(["atm", "register", "--harness", "codex"]).is_ok()
        );
        assert!(
            crate::commands::Cli::try_parse_from([
                "atm",
                "register",
                "--harness",
                "codex",
                "--team",
                "other"
            ])
            .is_err()
        );
        assert!(
            crate::commands::Cli::try_parse_from([
                "atm",
                "register",
                "--harness",
                "codex",
                "--as",
                "other"
            ])
            .is_err()
        );
    }
}

#[cfg(test)]
#[path = "../../tests/register_feature_acceptance.rs"]
mod register_feature_acceptance;
