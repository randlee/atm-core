//! Preserved storage error-contract coverage for the shared registry.

use atm_error::{self as errors, ErrorWire};

#[test]
fn reader_lane_dynamic_codes_keep_default_recovery_and_source() {
    let lane = crate::ReadLaneError::Unavailable {
        message: "reader stopped".to_owned(),
    };
    let error: sc_error::Error = lane.into();
    assert!(error.is(errors::ATM_DAEMON_UNAVAILABLE));
    assert_eq!(
        error.fields().hints,
        [errors::DEFAULT_ATM_DAEMON_UNAVAILABLE_HINT]
    );
    assert_eq!(
        ErrorWire::of(&error).cause.as_deref(),
        Some("mailbox reader lane is unavailable: reader stopped")
    );
}

#[test]
fn task_rejection_and_cron_failure_keep_code_wire_strings() {
    let task = crate::TaskRejected {
        code: errors::ATM_TASK_NOT_FOUND,
        detail: "missing".to_owned(),
    };
    let task_json = serde_json::to_value(&task).expect("serialize task rejection");
    assert_eq!(task_json["code"], "ATM_TASK_NOT_FOUND");
    let decoded: crate::TaskRejected =
        serde_json::from_value(task_json).expect("deserialize task rejection");
    assert!(decoded.into_atm_error().is(errors::ATM_TASK_NOT_FOUND));
    let failure = crate::CronFailure {
        kind: crate::CronFailureKind::Timeout,
        code: Some(errors::ATM_HOOK_TIMEOUT),
        detail: crate::CronDiagnosticDetail::parse("timed out".to_owned()).expect("detail"),
    };
    let json = serde_json::to_value(&failure).expect("serialize cron failure");
    assert_eq!(json["code"], "ATM_HOOK_TIMEOUT");
    assert_eq!(
        serde_json::from_value::<crate::CronFailure>(json).expect("deserialize cron failure"),
        failure
    );
}
