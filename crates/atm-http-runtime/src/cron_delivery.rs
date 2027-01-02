//! Production adapters for persisted cron delivery intents.

use sc_error::Error;
use std::sync::Arc;

use crate::StorageAndNudgeRouter;
use crate::router_support::validate_roster_member;
use atm_core::boundary::{
    BuiltInNudgeTemplateKind, CronFailure, CronLifecycleEvent, CronLifecycleNudge,
    CronLifecycleNudgeEmitter, CronLifecycleNudger, CronModuleMailDelivery, CronModuleMailIntent,
    CronName, CronNoticeIntent, CronNoticeKey, CronRunPermit, CronSchedule, DeliveryReceipt,
    ResolvedBuiltInNudgeTemplate, sealed,
};

use atm_core::send::{default_template, render_cron_lifecycle_nudge};

/// Routes committed lifecycle notices through the dedicated direct-prompt port.
#[derive(Clone)]
pub struct CronLifecycleNudgerAdapter {
    router: StorageAndNudgeRouter,
    emitter: Arc<dyn CronLifecycleNudgeEmitter>,
}

impl CronLifecycleNudgerAdapter {
    #[must_use]
    pub fn new(router: StorageAndNudgeRouter, emitter: Arc<dyn CronLifecycleNudgeEmitter>) -> Self {
        Self { router, emitter }
    }
}

#[async_trait::async_trait]
impl CronLifecycleNudger for CronLifecycleNudgerAdapter {
    async fn deliver(&self, intent: &CronNoticeIntent) -> Result<DeliveryReceipt, Error> {
        self.deliver_event(
            intent.key(),
            intent.team(),
            intent.recipient(),
            intent.name(),
            intent.event(),
        )
        .await
    }

    async fn deliver_fallback_failure(
        &self,
        key: CronNoticeKey,
        schedule: &CronSchedule,
        failure: &CronFailure,
    ) -> Result<DeliveryReceipt, Error> {
        let name = CronName::parse(&schedule.name)?;
        self.deliver_event(
            key,
            &schedule.team,
            &schedule.created_by,
            &name,
            &CronLifecycleEvent::Error {
                failure: failure.clone(),
            },
        )
        .await
    }
}

impl CronLifecycleNudgerAdapter {
    async fn deliver_event(
        &self,
        key: CronNoticeKey,
        team: &atm_core::types::TeamName,
        recipient: &atm_core::types::AgentName,
        name: &CronName,
        event: &CronLifecycleEvent,
    ) -> Result<DeliveryReceipt, Error> {
        if let Err(error) = validate_roster_member(&self.router.service_runtime, team, recipient) {
            if error.code() == atm_error::ATM_AGENT_NOT_FOUND {
                return Ok(DeliveryReceipt::RecipientUnavailable);
            }
            return Err(error);
        }
        let override_row = self
            .router
            .service_runtime
            .load_nudge_template_override(team, BuiltInNudgeTemplateKind::Cron)?;
        let body = match override_row {
            Some(row) if row.is_disabled() => None,
            Some(row) => row.template_body().map(ToOwned::to_owned),
            None => Some(default_template(BuiltInNudgeTemplateKind::Cron).to_owned()),
        };
        let template = ResolvedBuiltInNudgeTemplate {
            kind: BuiltInNudgeTemplateKind::Cron,
            body,
        };
        let Some(rendered_nudge) = render_cron_lifecycle_nudge(&template, name, event)? else {
            return Ok(DeliveryReceipt::Suppressed);
        };
        let Some((target, direct)) = self
            .router
            .service_runtime
            .resolve_cron_lifecycle_nudge_target(team, recipient, rendered_nudge.clone())?
        else {
            return Ok(DeliveryReceipt::RecipientUnavailable);
        };
        self.emitter
            .emit(
                &CronLifecycleNudge {
                    key,
                    team: team.clone(),
                    recipient: recipient.clone(),
                    rendered_nudge,
                },
                &target,
                direct.as_ref(),
            )
            .await
    }
}

/// Delivers module output as ordinary canonical mail under the run permit.
#[derive(Clone)]
pub struct CronModuleMailDeliveryAdapter {
    router: StorageAndNudgeRouter,
}

impl CronModuleMailDeliveryAdapter {
    #[must_use]
    pub fn new(router: StorageAndNudgeRouter) -> Self {
        Self { router }
    }
}

#[async_trait::async_trait]
impl CronModuleMailDelivery for CronModuleMailDeliveryAdapter {
    async fn deliver(
        &self,
        intent: &CronModuleMailIntent,
        permit: &CronRunPermit,
    ) -> Result<DeliveryReceipt, Error> {
        self.router.deliver_cron_module_mail(intent, permit).await
    }
}

impl sealed::Sealed for CronLifecycleNudgerAdapter {}
impl sealed::Sealed for CronModuleMailDeliveryAdapter {}

#[cfg(test)]
mod tests {
    use super::*;
    use atm_core::boundary::{CronLifecycleNudgeTarget, DirectSessionTarget, RosterHarness};
    use atm_core::test_support as atm_storage;
    use atm_runtime_test_support::RecordingCronLifecycleNudgeEmitter;
    use atm_storage::contract::CodexThreadId;

    #[tokio::test]
    async fn bare_cron_creator_can_receive_a_notice_over_the_registered_session() {
        let fixture = crate::storage_and_nudge_router::tests::fixture(true, None, None);
        let team = "test-team".parse().unwrap();
        let recipient: atm_core::types::AgentName = "bare-creator".parse().unwrap();
        let roster = fixture.router.service_runtime.shared_roster_store_arc();
        let mut snapshot = roster.load_roster(&team).unwrap();
        let mut member = snapshot
            .members
            .iter()
            .find(|row| row.agent_name.as_str() == "recipient")
            .unwrap()
            .clone();
        member.agent_name = recipient.clone();
        member.harness = RosterHarness::CodexCli;
        member.recipient_pane_id = None;
        member.metadata_json.clear();
        snapshot.members.push(member);
        roster.save_roster(&snapshot).unwrap();
        let thread = CodexThreadId::parse("12345678-1234-1234-1234-123456789abc").unwrap();
        let observed_at = "2027-01-01T00:00:00Z".parse().unwrap();
        assert_eq!(
            fixture
                .router
                .service_runtime
                .report_harness_session(
                    &team,
                    &recipient,
                    atm_core::protocol::HarnessIdentity {
                        harness: RosterHarness::CodexCli,
                        pid: None,
                        process_started_at: None,
                        process_name: None,
                        session_id: atm_core::types::SessionId::new(thread.as_str()).unwrap(),
                        session_state: atm_core::protocol::SessionState::Running,
                        launch: atm_core::protocol::LaunchKind::Cli,
                        product: None,
                        host: None,
                        observed_at,
                        changed_at: observed_at,
                        delivery: Default::default(),
                    },
                )
                .map(|outcome| outcome.duplicate),
            Some(false),
        );

        let emitter = Arc::new(RecordingCronLifecycleNudgeEmitter::default());
        let accepted = DeliveryReceipt::Accepted {
            receipt_id: "recorded-direct".to_owned(),
        };
        emitter
            .replies
            .lock()
            .unwrap()
            .push_back(Ok(accepted.clone()));
        let adapter = CronLifecycleNudgerAdapter::new(fixture.router, emitter.clone());
        let key = CronNoticeKey {
            schedule_id: atm_storage::CronScheduleId::new(7),
            generation: atm_storage::CronGeneration::FIRST,
            transition_seq: 1,
        };
        let name = CronName::parse("example").unwrap();
        let event = CronLifecycleEvent::Stopped {
            message: atm_storage::CronDiagnosticDetail::parse("stop condition met".to_owned())
                .unwrap(),
        };
        let receipt = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            adapter.deliver_event(key, &team, &recipient, &name, &event),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(receipt, accepted);
        let emitted = emitter.emitted.lock().unwrap();
        let [(notice, fallback, direct)] = emitted.as_slice() else {
            panic!("expected one typed cron notice");
        };
        assert_eq!(notice.key, key);
        assert_eq!(notice.recipient, recipient);
        assert!(matches!(fallback, CronLifecycleNudgeTarget::Unconfigured));
        assert_eq!(direct, &Some(DirectSessionTarget::CodexQueue { thread }));
    }
}
