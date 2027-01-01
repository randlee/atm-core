use super::*;

impl StorageAndNudgeRouter {
    pub(crate) fn write_with_request_id(
        &self,
        request: atm_core::send::WriteRequest,
        ingress: AuthenticatedIngress,
        deadline: RequestDeadline,
        request_id: RequestId,
    ) -> Pin<Box<dyn Future<Output = Result<ApiResponse, Error>> + Send + '_>> {
        Box::pin(async move {
            if request.caller_identity.as_str() != atm_core::caller_context::UNREGISTERED_SENDER
                && request.unregistered_session_id.is_some()
            {
                return Err(atm_error::atm_message_validation_failed(
                    "unregistered_session_id is restricted to unregistered sends",
                ));
            }
            if request.caller_identity.as_str() == atm_core::caller_context::UNREGISTERED_SENDER {
                self.validate_unregistered_send(&request, ingress.clone())?;
                return self
                    .write_unhooked(request, ingress, deadline, request_id)
                    .await;
            }
            let Some(commands) = self.hooks.task_commands.clone() else {
                return self
                    .write_unhooked(request, ingress, deadline, request_id)
                    .await;
            };
            match atm_core::boundary::TaskCommand::classify(ApiRequest::Write(Box::new(request))) {
                Ok(command) => {
                    self.call_task_command(&*commands, command, ingress, deadline, request_id)
                        .await
                }
                Err(ApiRequest::Write(request)) => {
                    self.write_unhooked(*request, ingress, deadline, request_id)
                        .await
                }
                Err(_) => unreachable!("classify returns a write request unchanged"),
            }
        })
    }

    fn validate_unregistered_send<'a>(
        &self,
        request: &'a atm_core::send::WriteRequest,
        ingress: AuthenticatedIngress,
    ) -> Result<&'a atm_core::types::SessionId, Error> {
        crate::router_support::require_local_ingress(
            ingress,
            "unregistered sends require local ingress",
        )?;
        if request.task_id.is_some()
            || request.task_op.is_some()
            || request.task_complete.is_some()
            || request.requires_ack
            || request.acknowledges_message_id.is_some()
            || request.parent_message_id.is_some()
            || request.thread_mode.is_some()
            || request.nudge_mode != NudgeMode::Immediate
        {
            return Err(atm_error::atm_message_validation_failed(
                "unregistered sends cannot perform task operations, request acknowledgements, or use threads",
            ));
        }
        let session = request
            .unregistered_session_id
            .as_ref()
            .ok_or_else(atm_error::atm_identity_unavailable)?;
        let target = request
            .to
            .as_ref()
            .ok_or_else(atm_error::atm_unregistered_recipient_forbidden)?;
        let team = target.team().unwrap_or(&request.caller_team);
        let member = self
            .service_runtime
            .resolve_roster_member_at_ingress(team, target.agent(), false)
            .map(|(_, member)| member)
            .unwrap_or_else(|| target.agent().clone());
        if team != &request.caller_team
            || target.host().is_some()
            || member.as_str() != atm_core::roles::ROLE_TEAM_LEAD
        {
            return Err(atm_error::atm_unregistered_recipient_forbidden());
        }
        Ok(session)
    }
}

pub(super) fn unregistered_host(
    configured: Option<String>,
    hostname: Option<String>,
    computername: Option<String>,
) -> String {
    [configured, hostname, computername]
        .into_iter()
        .flatten()
        .find(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}
