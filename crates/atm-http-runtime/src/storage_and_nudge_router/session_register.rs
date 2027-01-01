//! Local harness-session registration.

use std::path::{Component, Path};

use atm_core::api::{ApiResponse, AuthenticatedIngress, RequestDeadline};
use atm_core::boundary::RosterHarness;
use atm_core::protocol::{
    DirectDelivery, HarnessHookReport, HarnessIdentity, ResponseEnvelope, SessionRegisterRequest,
    SessionRegisterResponse, SessionState,
};
use atm_core::types::{HostName, IsoTimestamp};
use sc_error::Error;

use super::StorageAndNudgeRouter;

fn validate_socket_path(path: &Path, pid: Option<u32>) -> Result<(), Error> {
    let socket_pid = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| stem.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|stem| stem.parse::<u32>().ok());
    let valid = path.is_absolute()
        && path.extension().is_some_and(|ext| ext == "sock")
        && path.components().all(|part| part != Component::ParentDir)
        && socket_pid.is_some();
    if !valid || pid.is_some_and(|pid| Some(pid) != socket_pid) {
        return Err(atm_error::atm_session_register_invalid_argument(
            "socket path must be absolute, contain no parent component, and end in the hook PID followed by .sock",
        ));
    }
    Ok(())
}

pub(super) fn runtime_record(
    report: HarnessHookReport,
    host: Option<HostName>,
    observed_at: IsoTimestamp,
    session_state: SessionState,
    delivery: DirectDelivery,
) -> HarnessIdentity {
    HarnessIdentity {
        harness: report.harness,
        pid: report.pid,
        session_id: report.session_id,
        launch: report.launch,
        product: report.product,
        host,
        observed_at,
        changed_at: observed_at,
        session_state,
        delivery,
        process_started_at: None,
        process_name: None,
    }
}

fn session_report(
    request: SessionRegisterRequest,
    host: Option<HostName>,
) -> Result<HarnessIdentity, Error> {
    match request.report.harness {
        RosterHarness::ClaudeCode => {
            if let Some(path) = &request.claude_socket {
                validate_socket_path(path, request.report.pid)?;
            }
        }
        RosterHarness::CodexCli => {
            atm_core::protocol::CodexThreadId::parse(request.report.session_id.as_ref())?;
        }
        _ => {
            return Err(atm_error::atm_session_register_invalid_argument(
                "unsupported harness",
            ));
        }
    }
    Ok(runtime_record(
        request.report,
        host,
        IsoTimestamp::now(),
        SessionState::Running,
        DirectDelivery {
            claude_socket: request.claude_socket,
            cross_session_inbound: request.cross_session_inbound,
        },
    ))
}

impl StorageAndNudgeRouter {
    pub(super) async fn session_register(
        &self,
        request: SessionRegisterRequest,
        ingress: AuthenticatedIngress,
        deadline: RequestDeadline,
    ) -> Result<ApiResponse, Error> {
        crate::router_support::require_local_ingress(
            ingress,
            "session registration requires local ingress",
        )
        .map_err(|_| atm_error::atm_session_register_local_only())?;
        let runtime = self.service_runtime.clone();
        let host = self.hooks.local_host.clone();
        self.control_path_sync_bridge
            .run(deadline, move || {
                let (team, member) = runtime
                    .resolve_roster_member_at_ingress(&request.team, &request.member, false)
                    .ok_or_else(|| {
                        atm_error::atm_session_register_invalid_argument("unknown roster member")
                    })?;
                let report = session_report(request, host)?;
                let (stored, duplicate) =
                    runtime.register_harness_session(&team, &member, report)?;
                Ok((team, member, stored, duplicate))
            })
            .await
            .map(|(team, member, stored, duplicate)| {
                if stored {
                    self.member_consumed(&team, &member);
                }
                ApiResponse::new(ResponseEnvelope::SessionRegister(SessionRegisterResponse {
                    stored,
                    duplicate,
                }))
            })
    }
}

pub(super) fn heartbeat_caller(
    runtime: &atm_core::LocalServiceRuntime,
    team: Option<atm_core::types::TeamName>,
    member: Option<atm_core::types::AgentName>,
    report: Option<&HarnessHookReport>,
) -> Result<(atm_core::types::TeamName, atm_core::types::AgentName), Error> {
    match (team, member, report) {
        (Some(team), Some(member), report) => {
            if let Some(report) = report {
                runtime.verify_session_owner(&report.session_id, &team, &member)?;
            }
            Ok((team, member))
        }
        (None, None, Some(report)) => runtime
            .session_owner(&report.session_id, true)
            .map(|owner| (owner.team, owner.member)),
        _ => Err(atm_error::atm_identity_unavailable()),
    }
}

pub(super) fn heartbeat_response(
    team: atm_core::types::TeamName,
    member: atm_core::types::AgentName,
    current: &atm_core::protocol::RosterRuntimeObservation,
    prior_pid: Option<u32>,
) -> atm_core::protocol::TeamMemberHeartbeatResponse {
    let recorded = current
        .harness_sessions
        .primary()
        .or_else(|| current.harness_sessions.sessions.last());
    let pid = recorded.and_then(|entry| entry.pid);
    atm_core::protocol::TeamMemberHeartbeatResponse {
        team,
        member,
        pid: pid.unwrap_or_default(),
        pid_changed: prior_pid.is_some_and(|previous| pid != Some(previous)),
        session_id: recorded.map(|entry| entry.session_id.clone()),
        last_active_at: current.last_active_at,
        state: current.state,
    }
}

#[cfg(test)]
mod claude_socket_path_tests {
    use super::validate_socket_path;
    use std::path::Path;

    #[test]
    fn parses_only_numeric_socket_names_with_representable_pids() {
        for (name, expected) in [
            ("1.sock", Some(1)),
            ("00042.sock", Some(42)),
            ("4294967295.sock", Some(u32::MAX)),
            ("4294967296.sock", None),
            ("123.txt", None),
            (".sock", None),
            ("-1.sock", None),
            ("１２.sock", None),
            ("1.sock.extra", None),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join(Path::new(name));
            assert_eq!(
                validate_socket_path(&path, expected).is_ok(),
                expected.is_some(),
                "{name}"
            );
        }
    }
}
