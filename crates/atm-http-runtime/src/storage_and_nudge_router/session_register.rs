//! Local harness-session registration.

use std::path::{Component, Path};

use atm_core::api::{ApiResponse, AuthenticatedIngress, RequestDeadline};
use atm_core::boundary::HarnessSessionRegistration;
use atm_core::protocol::{
    HarnessSessionAnnouncement, ResponseEnvelope, SessionRegisterRequest, SessionRegisterResponse,
};
use atm_core::types::IsoTimestamp;
use sc_error::Error;

use super::StorageAndNudgeRouter;

fn validate_socket_path(path: &Path) -> Result<(), Error> {
    let numeric_socket = path.extension().is_some_and(|ext| ext == "sock")
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit()));
    if !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || !numeric_socket
    {
        return Err(atm_error::atm_session_register_invalid_argument(
            "socket path must be absolute, contain no parent component, and end in <pid>.sock",
        ));
    }
    Ok(())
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
        self.control_path_sync_bridge.run(deadline, move || {
            let (team, member) = runtime.resolve_roster_member_at_ingress(&request.team, &request.member, false)
                .ok_or_else(|| atm_error::atm_session_register_invalid_argument("unknown roster member"))?;
            let registered_at = IsoTimestamp::now();
            let registration = match request.announcement {
                HarnessSessionAnnouncement::ClaudeCode { socket_path, cross_session_inbound } =>
                    HarnessSessionRegistration::ClaudeCode { socket_path, cross_session_inbound, registered_at },
                HarnessSessionAnnouncement::CodexCli { thread } =>
                    HarnessSessionRegistration::CodexCli { thread, registered_at },
            };
            let stored = runtime.shared_roster_store_arc().set_harness_session(&team, &member, Some(registration))?;
            tracing::info!(%team, %member, harness_session_id = %request.harness_session_id, stored, "harness session registered");
            Ok((team, member, stored))
        }).await.map(|(team, member, stored)| {
            if stored { self.member_consumed(&team, &member); }
            ApiResponse::new(ResponseEnvelope::SessionRegister(SessionRegisterResponse { stored }))
        })
    }
}
