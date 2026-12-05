//! Production adapters for persisted cron delivery intents.

use std::sync::Arc;

use crate::StorageAndNudgeRouter;
use crate::router_support::validate_roster_member;
use atm_core::boundary::{
    BuiltInNudgeTemplateKind, CronFailure, CronLifecycleEvent, CronLifecycleNudge,
    CronLifecycleNudgeEmitter, CronLifecycleNudger, CronModuleMailDelivery, CronModuleMailIntent,
    CronName, CronNoticeIntent, CronNoticeKey, CronRunPermit, CronSchedule, DeliveryReceipt,
    ResolvedBuiltInNudgeTemplate, sealed,
};
use atm_core::error::AtmError;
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
    async fn deliver(&self, intent: &CronNoticeIntent) -> Result<DeliveryReceipt, AtmError> {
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
    ) -> Result<DeliveryReceipt, AtmError> {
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
    ) -> Result<DeliveryReceipt, AtmError> {
        if let Err(error) = validate_roster_member(&self.router.service_runtime, team, recipient) {
            if error.code() == atm_core::error::AtmErrorCode::AgentNotFound {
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
        let Some(target) = self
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
    ) -> Result<DeliveryReceipt, AtmError> {
        self.router.deliver_cron_module_mail(intent, permit).await
    }
}

impl sealed::Sealed for CronLifecycleNudgerAdapter {}
impl sealed::Sealed for CronModuleMailDeliveryAdapter {}
