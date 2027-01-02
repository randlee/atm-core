use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use atm_core::api::{ApiRequest, DaemonApiClient};
use atm_core::boundary::RosterHarness;
use atm_core::caller_context::resolve_cli_mutation_caller_context;
use atm_core::process::{OsProcessProbe, ProcessProbe};
use atm_core::protocol::LaunchKind;
use atm_core::protocol::{
    CLI_SCHEMA_VERSION, CompatibilityPreflight, CompatibilityVerdict, HarnessHookReport,
    HttpApiVersion, ReleaseVersion, RequestEnvelope, ResponseEnvelope, SessionRegisterRequest,
};
use atm_core::types::SessionId;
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
    harness: Option<RegisterHarness>,
}

#[derive(Deserialize)]
struct SessionStart {
    session_id: String,
    cwd: Option<PathBuf>,
}

pub(super) fn hook_invocation() -> Result<Option<HarnessHookReport>> {
    std::env::var_os("ATM_HOOK_REPORT")
        .map(|raw| serde_json::from_slice(raw.as_encoded_bytes()).map_err(Into::into))
        .transpose()
}

fn enrich(
    mut report: HarnessHookReport,
    walked: Option<u32>,
    is_cli: impl Fn(u32) -> bool,
) -> HarnessHookReport {
    if let Some(pid) = walked {
        report.pid = Some(pid).filter(|&pid| report.launch == LaunchKind::Herdr || is_cli(pid));
        if report.launch != LaunchKind::Herdr {
            report.launch = if report.pid.is_some() {
                LaunchKind::Cli
            } else {
                LaunchKind::App
            };
        }
    }
    report
}

pub(super) fn os_enrich(report: HarnessHookReport) -> HarnessHookReport {
    let walked = atm_core::process::harness_pid(None, Some(report.harness));
    enrich(report, walked, |pid| OsProcessProbe.is_cli_harness(pid))
}

fn read_claude_socket() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CODE_MESSAGING_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn cross_session_inbound(project_dir: &Path, atm_home: &Path) -> String {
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

impl RegisterHarness {
    fn roster(self) -> RosterHarness {
        match self {
            Self::Claude => RosterHarness::ClaudeCode,
            Self::Codex => RosterHarness::CodexCli,
        }
    }
}

fn build_registration(
    caller: atm_core::caller_context::CallerContext,
    socket: Option<PathBuf>,
    session: SessionStart,
    report: Option<HarnessHookReport>,
    harness: RegisterHarness,
) -> Result<SessionRegisterRequest> {
    let report = report.unwrap_or(HarnessHookReport {
        pid: None,
        session_id: SessionId::new(&session.session_id)?,
        harness: harness.roster(),
        launch: LaunchKind::Cli,
        product: None,
    });
    let claude = report.harness == RosterHarness::ClaudeCode;
    let cross_session_inbound = if claude && socket.is_some() {
        let project = session.cwd.map_or_else(std::env::current_dir, Ok)?;
        Some(cross_session_inbound(
            &project,
            &atm_core::home::atm_home()?,
        ))
    } else {
        None
    };
    Ok(SessionRegisterRequest {
        team: caller.caller_team,
        member: caller.caller_identity,
        report,
        claude_socket: socket.filter(|_| claude),
        cross_session_inbound,
    })
}

impl RegisterCommand {
    pub async fn run(self, _observability: &CliObservability) -> Result<()> {
        let caller = resolve_cli_mutation_caller_context(None)?;
        if caller.caller_chat_id.is_some() {
            tracing::info!("register ignores chat identity and uses the base member");
        }
        let socket = read_claude_socket();
        let (harness, session, identity) = if let Some(harness) = self.harness {
            let hook = hook_invocation()?.map(os_enrich);
            if matches!(harness, RegisterHarness::Claude) && hook.is_none() && socket.is_none() {
                return Ok(());
            }
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            (harness, serde_json::from_str(&input)?, hook)
        } else {
            let (harness, session_id, product) = [
                (
                    RegisterHarness::Claude,
                    "CLAUDE_CODE_SESSION_ID",
                    "CLAUDE_CODE_ENTRYPOINT",
                ),
                (
                    RegisterHarness::Codex,
                    "CODEX_THREAD_ID",
                    "CODEX_INTERNAL_ORIGINATOR_OVERRIDE",
                ),
            ]
            .into_iter()
            .find_map(|(harness, key, marker)| {
                std::env::var(key)
                    .ok()
                    .map(|id| (harness, id, std::env::var(marker).ok()))
            })
            .ok_or_else(|| {
                atm_error::atm_session_register_invalid_argument(
                    "no harness session ID in the environment",
                )
            })?;
            (
                harness,
                SessionStart {
                    session_id: session_id.clone(),
                    cwd: None,
                },
                Some(os_enrich(HarnessHookReport {
                    session_id: SessionId::new(&session_id)?,
                    harness: harness.roster(),
                    launch: LaunchKind::App,
                    pid: None,
                    product,
                })),
            )
        };
        let request = build_registration(caller, socket, session, identity, harness)?;
        Self::run_with_endpoint(resolve_daemon_local_ipc_endpoint(), request).await
    }

    async fn run_with_endpoint(
        endpoint: Result<DaemonLocalIpcEndpoint, sc_error::Error>,
        request: SessionRegisterRequest,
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
                if response.duplicate {
                    println!(
                        "Duplicate ATM identity. Notify the team lead with both identities from atm members, warn the user, and wait before starting work."
                    );
                } else if !response.stored {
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
    fn hook_report_enriches_cli_and_preserves_pidless_app() {
        let report: HarnessHookReport = serde_json::from_value(serde_json::json!({
            "harness": "claude-code", "session_id": "session-a", "launch": "app"
        }))
        .unwrap();
        let processes = std::collections::BTreeMap::from([(41, true), (42, false)]);
        let cli = enrich(report.clone(), Some(41), |pid| processes[&pid]);
        assert_eq!(cli.pid, Some(41));
        assert_eq!(cli.launch, LaunchKind::Cli);
        let registration = build_registration(
            atm_core::caller_context::CallerContext {
                caller_identity: "member".parse().unwrap(),
                caller_chat_id: None,
                caller_team: "team".parse().unwrap(),
                activity_observation: None,
            },
            None,
            SessionStart {
                session_id: "session-a".into(),
                cwd: None,
            },
            Some(cli),
            RegisterHarness::Claude,
        )
        .unwrap();
        assert_eq!(registration.report.pid, Some(41));
        assert_eq!(registration.report.launch, LaunchKind::Cli);
        let app = enrich(report.clone(), Some(42), |pid| processes[&pid]);
        assert_eq!(app.pid, None);
        assert_eq!(app.launch, LaunchKind::App);
        let mut original = report.clone();
        original.pid = Some(123);
        let missing = enrich(original.clone(), None, |_| panic!("no process"));
        assert_eq!(missing, original);
        let mut herdr = report;
        herdr.launch = LaunchKind::Herdr;
        let herdr = enrich(herdr, Some(41), |pid| processes[&pid]);
        assert_eq!(herdr.pid, Some(41));
        assert_eq!(herdr.launch, LaunchKind::Herdr);
    }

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
        assert_eq!(cross_session_inbound(&project, &home), "");
        std::fs::write(&global, r#"{"crossSessionInbound":"global"}"#).unwrap();
        assert_eq!(cross_session_inbound(&project, &home), "global");
        std::fs::write(&shared, r#"{"crossSessionInbound":"shared"}"#).unwrap();
        assert_eq!(cross_session_inbound(&project, &home), "shared");
        std::fs::write(&local, r#"{"crossSessionInbound":" local "}"#).unwrap();
        assert_eq!(cross_session_inbound(&project, &home), " local ");
        std::fs::write(&local, "invalid json").unwrap();
        assert_eq!(cross_session_inbound(&project, &home), "shared");
        std::fs::write(&shared, "{}").unwrap();
        std::fs::write(&global, "invalid json").unwrap();
        assert_eq!(cross_session_inbound(&project, &home), "");
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn missing_context_fails_even_without_socket_and_valid_context_noops() {
        tokio::time::timeout(atm_core::test_support::HANG_GUARD, missing_context_cases())
            .await
            .expect("register context test hung");
    }

    async fn missing_context_cases() {
        use atm_core::test_support::EnvGuard;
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
            let result = RegisterCommand {
                harness: Some(RegisterHarness::Claude),
            }
            .run(&CliObservability::fallback())
            .await;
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
        for (identity, chat) in [("member:embedded", None), ("member", Some("ambient"))] {
            let _env = EnvGuard::set_many([
                ("ATM_IDENTITY", Some(identity)),
                ("ATM_TEAM", Some("test-team")),
                ("ATM_CHAT_ID", chat),
            ]);
            let caller = resolve_cli_mutation_caller_context(None).unwrap();
            assert!(caller.caller_chat_id.is_some());
            let request = build_registration(
                caller,
                None,
                SessionStart {
                    session_id: "12345678-1234-1234-1234-123456789abc".to_owned(),
                    cwd: None,
                },
                None,
                RegisterHarness::Codex,
            )
            .unwrap();
            assert_eq!(request.member.as_str(), "member");
        }
    }

    #[tokio::test]
    async fn old_daemon_skips_registration_and_current_daemon_receives_it() {
        tokio::time::timeout(atm_core::test_support::HANG_GUARD, daemon_version_cases())
            .await
            .expect("register version test hung");
    }

    async fn daemon_version_cases() {
        use atm_core::transport::testing::FakeClientTransport;
        use std::sync::{Arc, Mutex};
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
                        atm_core::protocol::SessionRegisterResponse {
                            stored: true,
                            duplicate: false,
                        },
                    ),
                    _ => unreachable!(),
                })
            });
            let request = SessionRegisterRequest {
                team: "test-team".parse().unwrap(),
                member: "member".parse().unwrap(),
                report: HarnessHookReport {
                    harness: RosterHarness::CodexCli,
                    session_id: SessionId::new("12345678-1234-1234-1234-123456789abc").unwrap(),
                    launch: LaunchKind::Cli,
                    pid: None,
                    product: None,
                },
                claude_socket: None,
                cross_session_inbound: None,
            };
            RegisterCommand::dispatch_registration(&transport, request)
                .await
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
#[path = "register/feature_acceptance_tests.rs"]
mod register_feature_acceptance;
