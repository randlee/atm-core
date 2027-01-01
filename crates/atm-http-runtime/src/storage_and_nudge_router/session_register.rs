//! Local harness-session registration.

use std::path::{Component, Path};

use atm_core::api::{ApiResponse, AuthenticatedIngress, RequestDeadline};
use atm_core::boundary::HarnessSessionRegistration;
use atm_core::boundary::RosterHarness;
use atm_core::protocol::{DirectDelivery, HarnessIdentity, SessionState};
use atm_core::protocol::{
    HarnessSessionAnnouncement, ResponseEnvelope, SessionRegisterRequest, SessionRegisterResponse,
};
use atm_core::types::{HostName, IsoTimestamp, SessionId};
use sc_error::Error;

use super::StorageAndNudgeRouter;

fn validate_socket_path(path: &Path) -> Result<(), Error> {
    if !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || atm_core::boundary::claude_socket_pid(path).is_none()
    {
        return Err(atm_error::atm_session_register_invalid_argument(
            "socket path must be absolute, contain no parent component, and end in <pid>.sock",
        ));
    }
    Ok(())
}

fn session_report(
    request: &SessionRegisterRequest,
    host: Option<HostName>,
    observed_at: IsoTimestamp,
) -> Result<Option<HarnessIdentity>, Error> {
    let Some(identity) = &request.identity else {
        return Ok(None);
    };
    let session_id = SessionId::new(&request.harness_session_id)
        .map_err(|error| atm_error::atm_session_register_invalid_argument(error.to_string()))?;
    let (harness, delivery) = match &request.announcement {
        HarnessSessionAnnouncement::ClaudeCode {
            socket_path,
            cross_session_inbound,
        } => {
            if atm_core::boundary::claude_socket_pid(socket_path) != identity.pid {
                return Err(atm_error::atm_session_register_invalid_argument(
                    "Claude socket PID differs from the hook PID",
                ));
            }
            (
                RosterHarness::ClaudeCode,
                DirectDelivery {
                    claude_socket: Some(socket_path.clone()),
                    cross_session_inbound: Some(cross_session_inbound.clone()),
                },
            )
        }
        HarnessSessionAnnouncement::CodexCli { thread } => {
            if thread.as_str() != session_id.as_ref() {
                return Err(atm_error::atm_session_register_invalid_argument(
                    "Codex thread differs from the hook session ID",
                ));
            }
            (RosterHarness::CodexCli, DirectDelivery::default())
        }
    };
    let process = identity.pid.and_then(atm_core::process::process_identity);
    Ok(Some(HarnessIdentity {
        harness,
        pid: identity.pid,
        session_id,
        session_state: SessionState::Running,
        process_started_at: process.as_ref().map(|process| process.started_at),
        process_name: process.map(|process| process.name),
        launch: identity.launch,
        product: identity.product.clone(),
        host,
        observed_at,
        changed_at: observed_at,
        delivery,
    }))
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
        if let HarnessSessionAnnouncement::ClaudeCode { socket_path, .. } = &request.announcement {
            validate_socket_path(socket_path)?;
        }
        let runtime = self.service_runtime.clone();
        let host = self.hooks.local_host.clone();
        self.control_path_sync_bridge.run(deadline, move || {
            let (team, member) = runtime.resolve_roster_member_at_ingress(&request.team, &request.member, false)
                .ok_or_else(|| atm_error::atm_session_register_invalid_argument("unknown roster member"))?;
            let registered_at = IsoTimestamp::now();
            let duplicate = session_report(&request, host, registered_at)?
                .and_then(|report| runtime.report_harness_session(&team, &member, report))
                .unwrap_or(false);
            if duplicate {
                return Ok((team, member, false, true));
            }
            let registration = match request.announcement {
                HarnessSessionAnnouncement::ClaudeCode { socket_path, cross_session_inbound } =>
                    HarnessSessionRegistration::ClaudeCode { socket_path, cross_session_inbound, registered_at },
                HarnessSessionAnnouncement::CodexCli { thread } =>
                    HarnessSessionRegistration::CodexCli { thread, registered_at },
            };
            let stored = runtime.shared_roster_store_arc().set_harness_session(&team, &member, Some(registration))?;
            tracing::info!(%team, %member, harness_session_id = %request.harness_session_id, stored, "harness session registered");
            Ok((team, member, stored, false))
        }).await.map(|(team, member, stored, duplicate)| {
            if stored { self.member_consumed(&team, &member); }
            ApiResponse::new(ResponseEnvelope::SessionRegister(SessionRegisterResponse { stored, duplicate }))
        })
    }
}
