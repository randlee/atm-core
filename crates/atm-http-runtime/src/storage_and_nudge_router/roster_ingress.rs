use atm_core::api::{ApiResponse, RequestDeadline};
use sc_error::Error;

use atm_core::list::ListQuery;
use atm_core::protocol::ResponseEnvelope;
use atm_core::read::{PeekQuery, ReadQuery};

use super::StorageAndNudgeRouter;

impl StorageAndNudgeRouter {
    fn mailbox(&self) -> Result<&std::sync::Arc<dyn atm_runtime::AsyncMailboxRuntime>, Error> {
        self.async_mailbox_runtime.as_ref().ok_or_else(|| {
            atm_error::atm_daemon_unavailable_default(
                "async mailbox runtime was not installed at daemon startup",
            )
        })
    }

    pub(crate) async fn list_messages(
        &self,
        mut query: ListQuery,
        deadline: RequestDeadline,
    ) -> Result<ApiResponse, Error> {
        atm_core::list::canonicalize_roster_aliases(
            &mut query,
            |team, member, allow_database_wide_alias| {
                self.service_runtime.resolve_roster_member_at_ingress(
                    team,
                    member,
                    allow_database_wide_alias,
                )
            },
        );
        if query.task_ledger.is_some() {
            if deadline.expired() {
                return Err(atm_error::atm_daemon_unavailable_default(
                    "request deadline expired before task-ledger inspection",
                ));
            }
            let read_deadline = atm_runtime::read_deadline(deadline)?;
            return atm_core::list::list_task_ledger_with_runtime_async(
                query,
                &self.service_runtime,
                read_deadline,
            )
            .await
            .map(ResponseEnvelope::List)
            .map(ApiResponse::new);
        }
        let runtime = self.mailbox()?;
        let command = atm_core::list::prepare_async_list(&query)?;
        runtime
            .list_command(command, deadline)
            .await
            .map(ResponseEnvelope::List)
            .map(ApiResponse::new)
    }

    pub(super) async fn peek_messages(
        &self,
        mut query: PeekQuery,
        deadline: RequestDeadline,
    ) -> Result<ApiResponse, Error> {
        let runtime = self.mailbox()?;
        atm_core::read::canonicalize_peek_roster_aliases(
            &mut query,
            |team, member, allow_database_wide_alias| {
                self.service_runtime.resolve_roster_member_at_ingress(
                    team,
                    member,
                    allow_database_wide_alias,
                )
            },
        );
        let command = atm_core::read::async_projection::prepare_async_peek(&query)?;
        runtime
            .peek_command(command, deadline)
            .await
            .map(Box::new)
            .map(ResponseEnvelope::Peek)
            .map(ApiResponse::new)
    }

    pub(super) async fn receive_messages_with_origin(
        &self,
        mut query: ReadQuery,
        deadline: RequestDeadline,
        origin: atm_core::send::MessageWriteOrigin,
    ) -> Result<ApiResponse, Error> {
        let runtime = self.mailbox()?;
        atm_core::read::canonicalize_roster_aliases(
            &mut query,
            |team, member, allow_database_wide_alias| {
                self.service_runtime.resolve_roster_member_at_ingress(
                    team,
                    member,
                    allow_database_wide_alias,
                )
            },
        );
        let observation = query.activity_observation.clone();
        super::validate_activity(&self.service_runtime, observation.as_ref())?;
        let command =
            atm_core::read::async_projection::prepare_async_read(&query)?.with_write_origin(origin);
        let outcome = runtime.read_command(command, deadline).await?;
        if observation.as_ref().is_some_and(|observation| {
            observation.team == outcome.team && observation.member == outcome.agent
        }) {
            self.member_consumed(&outcome.team, &outcome.agent);
        }
        Ok(ApiResponse::new(ResponseEnvelope::Receive(Box::new(
            outcome,
        ))))
    }
}
