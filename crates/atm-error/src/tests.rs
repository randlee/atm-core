use super::*;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Classifications {
    codes: Vec<Row>,
}
#[derive(Deserialize)]
struct Row {
    wire: String,
    class: String,
    exit_new: u8,
    status_new: u16,
}

#[test]
fn every_classification_has_its_wire_class_exit_and_status() {
    let data: Classifications = serde_json::from_str(include_str!(
        "../../../docs/plans/phase-bx/error-classification.json"
    ))
    .unwrap();
    assert!(atm_config_parse_failed("x").class_is(CONFIG));
    assert!(atm_message_validation_failed("x").class_is(sc_error::standard::ARGUMENT));
    assert!(atm_internal_error("x").class_is(sc_error::standard::INTERNAL));
    assert_eq!(data.codes.len(), 154);
    assert_eq!(ALL.len(), 154);
    for row in data.codes {
        let code = code_from_wire(&row.wire).unwrap();
        assert_eq!(code.class().name(), row.class, "{}", row.wire);
        let error = sc_error::Error::from_code(code, "test detail");
        assert_eq!(
            sc_error_cli::exit_code(&error, ATM_EXIT),
            row.exit_new,
            "{}",
            row.wire
        );
        assert_eq!(
            sc_error_http::status_or(&error, ATM_STATUS, 503),
            row.status_new,
            "{}",
            row.wire
        );
    }
    assert_eq!(
        sc_error::uncovered_classes(ATM_EXIT, CLASSES),
        vec![INTERNAL, OUTCOME_UNKNOWN, DEPENDENCY, ADVISORY]
    );
    assert_eq!(
        sc_error::uncovered_classes(ATM_STATUS, CLASSES),
        vec![
            INTERNAL,
            CONFIG,
            RUNTIME,
            STORE,
            FILE_REFERENCE,
            OBSERVABILITY,
            SERIALIZATION,
            TIMEOUT,
            OUTCOME_UNKNOWN,
            DEPENDENCY,
            ADVISORY
        ]
    );
    assert!(sc_error::duplicate_wires(&[ALL]).is_empty());
    assert_eq!(
        sc_error::empty_hints(&[ALL]),
        vec![
            "ATM_DAEMON_UNAVAILABLE",
            "ATM_DAEMON_CONNECTION_SATURATED",
            "ATM_MESSAGE_VALIDATION_FAILED",
            "ATM_OBSERVABILITY_BOOTSTRAP_FAILED",
            "ATM_HOOK_REFUSED"
        ]
    );
}

#[derive(Debug, Serialize, Deserialize)]
struct CodeHolder {
    #[serde(with = "crate::code_serde")]
    code: sc_error::Code,
    #[serde(with = "crate::code_serde::option")]
    optional: Option<sc_error::Code>,
}
#[test]
fn code_serde_round_trips_all_wires_and_rejects_unknown() {
    for &code in ALL {
        for optional in [None, Some(code)] {
            let original = CodeHolder { code, optional };
            let json = serde_json::to_string(&original).unwrap();
            let decoded: CodeHolder = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded.code, code);
            assert_eq!(decoded.optional, optional);
        }
    }
    let err = serde_json::from_str::<CodeHolder>(r#"{"code":"FUTURE_CODE","optional":null}"#)
        .unwrap_err();
    assert!(err.to_string().contains("FUTURE_CODE"));
    let err = serde_json::from_str::<CodeHolder>(
        r#"{"code":"ATM_HOOK_REFUSED","optional":"FUTURE_CODE"}"#,
    )
    .unwrap_err();
    assert!(err.to_string().contains("FUTURE_CODE"));
}
#[test]
fn wire_and_render_preserve_existing_messages_hints_and_causes() {
    let sample = atm_config_parse_failed("bad config").with_source("file missing");
    assert_eq!(
        serde_json::to_string(&ErrorWire::of(&sample)).unwrap(),
        r#"{"code":"ATM_CONFIG_PARSE_FAILED","message":"bad config\n  Recovery: Repair the active ATM configuration and retry.","cause":"file missing"}"#
    );
    let cases = [
        (
            atm_config_parse_failed("bad config"),
            "bad config\n  Recovery: Repair the active ATM configuration and retry.",
        ),
        (atm_hook_refused("no"), "no"),
        (
            atm_task_max_active_reached("limit", "finish a task"),
            "limit\n  Recovery: finish a task",
        ),
        (
            atm_config_parse_failed("bad")
                .with_hint("context recovery")
                .with_source("original cause"),
            "bad\n  Recovery: context recovery\n  Recovery: Repair the active ATM configuration and retry.",
        ),
        (
            atm_agent_not_found("a", "t").with_message("context: missing"),
            "context: missing\n  Recovery: Correct the ATM address or team selection and retry.",
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(render(&error), expected);
        let wire = ErrorWire::of(&error);
        let json = serde_json::to_string(&wire).unwrap();
        let restored: ErrorWire = serde_json::from_str(&json).unwrap();
        let decoded = restored.into_error().unwrap();
        assert_eq!(ErrorWire::of(&decoded), wire);
        assert_eq!(render(&decoded), expected);
    }
    let duplicate =
        atm_config_parse_failed("bad").with_hint("Repair the active ATM configuration and retry.");
    let wire = ErrorWire::of(&duplicate);
    assert_eq!(ErrorWire::of(&wire.clone().into_error().unwrap()), wire);
    let unknown = ErrorWire {
        code: "UNKNOWN_CODE".into(),
        message: "x".into(),
        cause: None,
    };
    assert_eq!(
        unknown.into_error().unwrap_err().to_string(),
        "unknown ATM error code: UNKNOWN_CODE"
    );
}
#[test]
fn foreign_recovery_precedes_local_recovery() {
    let wire = ErrorWire {
        code: ATM_CONFIG_PARSE_FAILED.wire().into(),
        message: "bad\n  Recovery: foreign hint".into(),
        cause: None,
    };
    assert_eq!(
        render(&wire.into_error().unwrap()),
        "bad\n  Recovery: foreign hint\n  Recovery: Repair the active ATM configuration and retry."
    );
}
#[test]
fn observability_bootstrap_adds_one_matching_recovery() {
    for (detail, hint) in [
        (
            "failed to create retained log directory x",
            "Create the retained-log directory or repair its ownership and permissions, then retry.",
        ),
        (
            "failed to open retained log file x",
            "Make the retained log path a writable regular file, then retry.",
        ),
        (
            "invalid ATM_LOG value x",
            "Set ATM_LOG to trace, debug, info, warn, error, or off, then retry.",
        ),
        (
            "other",
            "Check the retained-log directory and file permissions, then restart the daemon.",
        ),
    ] {
        assert_eq!(
            render(&observability_bootstrap(detail)),
            format!("{detail}\n  Recovery: {hint}")
        );
    }
}
#[test]
fn custom_and_default_recoveries_do_not_duplicate_hints() {
    for (error, default) in [
        (
            atm_daemon_unavailable("offline"),
            DEFAULT_ATM_DAEMON_UNAVAILABLE_HINT,
        ),
        (
            atm_daemon_connection_saturated("busy"),
            DEFAULT_ATM_DAEMON_CONNECTION_SATURATED_HINT,
        ),
        (
            atm_message_validation_failed("invalid"),
            DEFAULT_ATM_MESSAGE_VALIDATION_FAILED_HINT,
        ),
    ] {
        for hint in [default, "custom recovery"] {
            let with_recovery = error.clone().with_hint(hint);
            assert_eq!(with_recovery.fields().hints, vec![hint]);
            let wire = ErrorWire::of(&with_recovery);
            assert_eq!(ErrorWire::of(&wire.clone().into_error().unwrap()), wire);
        }
    }
}

#[test]
fn uncertain_delivery_set_is_exact() {
    for &code in ALL {
        assert_eq!(
            is_delivery_uncertain(code),
            [
                ATM_DAEMON_MAY_HAVE_EXECUTED,
                REMOTE_DELIVERY_UNCONFIRMED,
                ATM_WAIT_TIMEOUT
            ]
            .contains(&code)
        );
    }
}
