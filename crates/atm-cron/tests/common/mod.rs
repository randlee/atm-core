use std::sync::Arc;

use atm_cron::CronEngineDeps;
use atm_runtime_test_support::{
    RecordingCronLifecycleNudger, RecordingCronModuleMailDelivery, ScriptedCronHookRunner,
};

pub fn engine_deps(
    runner: Arc<ScriptedCronHookRunner>,
    transitions: Arc<atm_storage::testing::InMemoryCronTransitionStore>,
) -> CronEngineDeps {
    CronEngineDeps {
        runner,
        transitions,
        lifecycle_delivery: Arc::new(RecordingCronLifecycleNudger::default()),
        module_mail_delivery: Arc::new(RecordingCronModuleMailDelivery::default()),
    }
}
