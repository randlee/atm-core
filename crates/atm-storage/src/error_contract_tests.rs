//! Preserved storage error-contract coverage for the shared registry.

use atm_error::{self as errors, ErrorWire};

#[test]
fn serializes_only_the_error_contract() {
    let error = errors::from_code_with_defaults(errors::ATM_MEMBER_NOT_FOUND, "member missing");
    assert_eq!(
        serde_json::to_string(&ErrorWire::of(&error)).expect("serialize error"),
        r#"{"code":"ATM_MEMBER_NOT_FOUND","message":"member missing\n  Recovery: Confirm the target team and member before retrying."}"#
    );
}

#[test]
fn member_not_found_preserves_its_stable_code() {
    assert!(
        errors::atm_member_not_found("test-agent", "test-team").is(errors::ATM_MEMBER_NOT_FOUND)
    );
}

#[test]
fn template_variable_resolution_uses_one_diagnostic_and_recovery_guidance() {
    let error = errors::template_variable_resolution_failed("unbound variable 'missing'");
    assert!(error.is(errors::TEMPLATE_VARIABLE_RESOLUTION_FAILED));
    assert_eq!(
        errors::render(&error)
            .matches("unbound variable 'missing'")
            .count(),
        1
    );
    assert!(ErrorWire::of(&error).cause.is_none());
    assert!(error.fields().hints.join("; ").contains("provide values"));
}

#[test]
fn template_required_variable_missing_preserves_its_stable_code() {
    let error = errors::template_required_variable_missing("ATM_TEAM");
    assert!(error.is(errors::TEMPLATE_REQUIRED_VARIABLE_MISSING));
    assert!(errors::render(&error).contains("ATM_TEAM"));
}

#[test]
fn agent_not_found_names_the_roster_repair_command() {
    let error = errors::atm_agent_not_found("test-agent", "test-team");
    assert!(error.is(errors::ATM_AGENT_NOT_FOUND));
    assert!(errors::render(&error).contains("atm teams add-member test-team test-agent"));
}

#[test]
fn remote_delivery_unconfirmed_has_its_stable_wire_code() {
    let error = errors::remote_delivery_unconfirmed("peer response deadline elapsed");
    assert_eq!(error.code().wire(), "REMOTE_DELIVERY_UNCONFIRMED");
    assert_eq!(
        errors::code_from_wire("REMOTE_DELIVERY_UNCONFIRMED"),
        Some(errors::REMOTE_DELIVERY_UNCONFIRMED)
    );
}

#[test]
fn peer_wire_policy_errors_keep_structured_codes_and_actionable_recovery() {
    let cases = [
        (
            errors::atm_peer_wire_mode_invalid("unsupported value"),
            "ATM_PEER_WIRE_MODE_INVALID",
            "mutual-tls",
        ),
        (
            errors::atm_peer_wire_mode_source_forbidden("ATM_PEER_WIRE_SECURITY"),
            "ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN",
            "daemon launch argument",
        ),
    ];
    for (error, code, recovery) in cases {
        assert_eq!(error.code().wire(), code);
        assert!(errors::VALIDATION_CLASSES.contains(&error.class()));
        assert!(errors::render(&error).contains(recovery));
        assert!(
            serde_json::to_string(&ErrorWire::of(&error))
                .expect("serialize structured peer-wire error")
                .contains(code)
        );
    }
}

#[test]
fn detail_prevents_nested_recovery_guidance() {
    let inner = errors::atm_message_validation_failed("invalid caller identity")
        .with_hint(errors::DEFAULT_ATM_MESSAGE_VALIDATION_FAILED_HINT);
    let outer = errors::atm_identity_invalid(inner.fields().message);
    assert_eq!(errors::render(&outer).matches("Recovery:").count(), 1);
    assert!(errors::render(&outer).contains("invalid caller identity"));
}

#[test]
fn observability_bootstrap_guidance_matches_the_failing_os_operation() {
    let directory = errors::observability_bootstrap(
        "failed to create retained log directory /tmp/atm/logs: permission denied",
    );
    let file = errors::observability_bootstrap(
        "failed to open retained log file /tmp/atm/logs/atm.log.jsonl during startup: is a directory",
    );
    assert!(
        directory
            .fields()
            .hints
            .join("; ")
            .contains("ownership and permissions")
    );
    assert!(
        file.fields()
            .hints
            .join("; ")
            .contains("writable regular file")
    );
}

#[test]
fn herdr_and_mixed_backend_codes_have_specific_catalog_guidance() {
    for code in [
        errors::ATM_ROSTER_MIXED_LOCAL_BACKEND,
        errors::ATM_HERDR_AGENT_NOT_VISIBLE,
        errors::ATM_POST_SEND_HERDR_PROMPT_FAILED,
        errors::ATM_HERDR_PROMPT_FAILED,
        errors::ATM_HERDR_UNAVAILABLE,
        errors::ATM_ROSTER_NO_LEAD,
        errors::ATM_ROSTER_MULTIPLE_LEADS,
        errors::ATM_ROSTER_RESERVED_NAME,
        errors::ATM_TASK_STALLED,
        errors::ATM_MEMBER_BLOCKED,
    ] {
        let error = errors::from_code_with_defaults(code, "");
        assert!(
            !error
                .fields()
                .hints
                .join("; ")
                .contains("logged diagnostic")
        );
        assert!(!errors::render(&error).contains("Inspect the logged diagnostic"));
    }
}

#[test]
fn adapter_cause_is_preserved_without_changing_the_error_code() {
    let error = errors::atm_daemon_unavailable("daemon connection failed")
        .with_hint(errors::DEFAULT_ATM_DAEMON_UNAVAILABLE_HINT)
        .with_source(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "connection refused",
        ));
    assert!(error.is(errors::ATM_DAEMON_UNAVAILABLE));
    assert_eq!(
        ErrorWire::of(&error).cause.as_deref(),
        Some("connection refused")
    );
    assert!(
        serde_json::to_string(&ErrorWire::of(&error))
            .expect("serialize error")
            .contains(r#""cause":"connection refused""#)
    );
}

#[test]
fn context_preserves_code_cause_detail_and_recovery() {
    let error = errors::template_render_verification_failed("template render verification failed")
        .with_source("adapter rejected body");
    let message = format!("stored template notice.md.j2: {}", error.fields().message);
    let error = error.with_message(message);
    assert!(error.is(errors::TEMPLATE_RENDER_VERIFICATION_FAILED));
    assert_eq!(
        ErrorWire::of(&error).cause.as_deref(),
        Some("adapter rejected body")
    );
    assert!(
        error
            .fields()
            .message
            .starts_with("stored template notice.md.j2:")
    );
    assert_eq!(errors::render(&error).matches("Recovery:").count(), 1);
}

#[test]
fn daemon_may_have_executed_is_fail_closed_before_a_new_attempt() {
    let error = errors::atm_daemon_may_have_executed("request write was interrupted");
    assert!(error.is(errors::ATM_DAEMON_MAY_HAVE_EXECUTED));
    assert!(errors::render(&error).contains("Inspect the mailbox"));
    assert!(errors::render(&error).contains("before attempting"));
    assert!(!errors::render(&error).contains("retry this"));
}

#[test]
fn decomposed_template_include_forbidden_has_its_stable_wire_code() {
    let error = errors::decomposed_template_include_forbidden();
    assert_eq!(error.code().wire(), "DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN");
    assert_eq!(
        errors::code_from_wire("DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN"),
        Some(errors::DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN)
    );
}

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
