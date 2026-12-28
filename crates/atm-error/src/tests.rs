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
        assert_eq!(status_for(&error), row.status_new, "{}", row.wire);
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
            "TEMPLATE_CONTENT_NOT_UTF8",
            "ATM_OBSERVABILITY_BOOTSTRAP_FAILED",
            "ATM_POST_SEND_PANE_MISSING",
            "ATM_POST_SEND_TMUX_SEND_FAILED",
            "ATM_POST_SEND_GRAFT_UNAVAILABLE",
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

#[test]
fn hook_and_cron_rows_preserve_existing_rendered_text() {
    for (error, expected) in [
        (
            atm_hook_exit("exit 2: boom"),
            "HOOK.EXIT: exit 2: boom\n  Recovery: Fix the hook module so it starts and exits with a valid reply, then retry.",
        ),
        (
            atm_hook_timeout("bk", "no reply within 2500 ms"),
            "HOOK.TIMEOUT: phase bk: no reply within 2500 ms\n  Recovery: Make the hook reply within its timeout or raise the timeout within the budget, then retry.",
        ),
        (
            atm_hook_malformed("empty atm-action list"),
            "HOOK.MALFORMED: empty atm-action list\n  Recovery: Make the hook reply match the JSON reply contract, then retry.",
        ),
        (
            atm_hook_module_invalid("cron.tick is not a task hook"),
            "HOOK.MODULE_INVALID: cron.tick is not a task hook\n  Recovery: Register a task hook module path and name the hook from the supported list, then retry.",
        ),
        (
            atm_cron_expr_invalid("bad field"),
            "CRON.EXPR_INVALID: bad field\n  Recovery: Use a five-field cron expression or an --until time later than now, then retry.",
        ),
        (
            template_content_not_utf8(),
            "Correct the invalid ATM request or state before retrying.",
        ),
    ] {
        assert_eq!(render(&error), expected);
        let wire = ErrorWire::of(&error);
        assert_eq!(ErrorWire::of(&wire.clone().into_error().unwrap()), wire);
    }
}

#[test]
fn post_send_defaults_preserve_the_original_message_without_a_hint() {
    for (error, code) in [
        (
            atm_post_send_pane_missing_default(),
            ATM_POST_SEND_PANE_MISSING,
        ),
        (
            atm_post_send_tmux_send_failed_default(),
            ATM_POST_SEND_TMUX_SEND_FAILED,
        ),
        (
            atm_post_send_graft_unavailable_default(),
            ATM_POST_SEND_GRAFT_UNAVAILABLE,
        ),
    ] {
        assert_eq!(error.code(), code);
        assert!(error.fields().hints.is_empty());
        assert_eq!(
            render(&error),
            "Repair the configured post-send target and retry if delivery is required."
        );
        let wire = ErrorWire::of(&error);
        assert_eq!(ErrorWire::of(&wire.clone().into_error().unwrap()), wire);
        assert_eq!(
            render(&sc_error::Error::from_code(code, "custom detail")),
            "custom detail"
        );
    }
}

#[test]
fn runtime_code_defaults_and_wire_recovery_are_not_duplicated() {
    for (code, hint) in [
        (ATM_DAEMON_UNAVAILABLE, DEFAULT_ATM_DAEMON_UNAVAILABLE_HINT),
        (
            ATM_DAEMON_CONNECTION_SATURATED,
            DEFAULT_ATM_DAEMON_CONNECTION_SATURATED_HINT,
        ),
        (
            ATM_MESSAGE_VALIDATION_FAILED,
            DEFAULT_ATM_MESSAGE_VALIDATION_FAILED_HINT,
        ),
        (
            TEMPLATE_CONTENT_NOT_UTF8,
            DEFAULT_TEMPLATE_CONTENT_NOT_UTF8_HINT,
        ),
    ] {
        let original = from_code_with_defaults(code, "failure");
        assert_eq!(render(&original), format!("failure\n  Recovery: {hint}"));
        let wire = ErrorWire::of(&original);
        assert_eq!(ErrorWire::of(&wire.clone().into_error().unwrap()), wire);
        let custom = ErrorWire {
            code: code.wire().to_owned(),
            message: "failure\n  Recovery: caller hint".to_owned(),
            cause: None,
        };
        assert_eq!(
            render(&custom.into_error().unwrap()),
            "failure\n  Recovery: caller hint"
        );
    }
    assert_eq!(
        render(&from_code_with_defaults(ATM_CONFIG_PARSE_FAILED, "bad")),
        render(&sc_error::Error::from_code(ATM_CONFIG_PARSE_FAILED, "bad"))
    );
    assert_eq!(
        render(&from_code_with_defaults(ATM_HOOK_REFUSED, "no")),
        "no"
    );
}

#[test]
fn defaults_preserve_existing_text_and_rendered_converts_both_ways() {
    for (error, expected) in [
        (
            atm_daemon_unavailable_default("offline"),
            format!("offline\n  Recovery: {DEFAULT_ATM_DAEMON_UNAVAILABLE_HINT}"),
        ),
        (
            atm_daemon_connection_saturated_default("busy"),
            format!("busy\n  Recovery: {DEFAULT_ATM_DAEMON_CONNECTION_SATURATED_HINT}"),
        ),
        (
            atm_message_validation_failed_default("invalid"),
            format!("invalid\n  Recovery: {DEFAULT_ATM_MESSAGE_VALIDATION_FAILED_HINT}"),
        ),
        (
            template_content_not_utf8(),
            "Correct the invalid ATM request or state before retrying.".to_owned(),
        ),
    ] {
        let wire = ErrorWire::of(&error);
        let wrapped = Rendered::from(error);
        assert_eq!(wrapped.to_string(), expected);
        let restored: sc_error::Error = wrapped.into();
        assert_eq!(ErrorWire::of(&restored), wire);
        assert_eq!(render(&restored), expected);
    }
}

#[test]
fn error_serde_preserves_wire_and_rejects_unknown_codes() {
    #[derive(Serialize, Deserialize)]
    struct Envelope {
        #[serde(with = "crate::error_serde")]
        error: sc_error::Error,
    }
    let error = atm_config_parse_failed("bad config").with_source("file missing");
    let expected = ErrorWire::of(&error);
    let json = serde_json::to_string(&Envelope { error }).unwrap();
    assert_eq!(
        json,
        r#"{"error":{"code":"ATM_CONFIG_PARSE_FAILED","message":"bad config\n  Recovery: Repair the active ATM configuration and retry.","cause":"file missing"}}"#
    );
    let decoded: Envelope = serde_json::from_str(&json).unwrap();
    assert_eq!(ErrorWire::of(&decoded.error), expected);
    let no_cause = Envelope {
        error: atm_hook_refused("no"),
    };
    let json = serde_json::to_string(&no_cause).unwrap();
    assert_eq!(
        json,
        r#"{"error":{"code":"ATM_HOOK_REFUSED","message":"no"}}"#
    );
    let decoded: Envelope = serde_json::from_str(&json).unwrap();
    assert_eq!(
        ErrorWire::of(&decoded.error),
        ErrorWire::of(&no_cause.error)
    );
    let err = match serde_json::from_str::<Envelope>(
        r#"{"error":{"code":"UNKNOWN_CODE","message":"x"}}"#,
    ) {
        Ok(_) => panic!("unknown code must fail"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("UNKNOWN_CODE"));
}

#[test]
fn serde_json_maps_serialize_in_sorted_key_order() {
    let mut map = serde_json::Map::new();
    map.insert("zebra".into(), 1.into());
    map.insert("apple".into(), 2.into());
    map.insert("middle".into(), 3.into());
    assert_eq!(
        serde_json::to_string(&map).unwrap(),
        r#"{"apple":2,"middle":3,"zebra":1}"#
    );
}

#[test]
fn template_cause_constructors_keep_messages_recovery_and_sources() {
    let hint = "Correct the template source or its supplied variables before retrying.";
    let source = atm_config_parse_failed("underlying failure");
    for (error, code, detail, cause) in [
        (
            template_render_verification_failed_with_cause("bad output".to_owned()),
            TEMPLATE_RENDER_VERIFICATION_FAILED,
            "template verification render failed",
            "bad output",
        ),
        (
            template_include_unresolved_with_cause(source),
            TEMPLATE_INCLUDE_UNRESOLVED,
            "template include could not be resolved within its declared root",
            "underlying failure",
        ),
        (
            template_json_escape_migration_required("invalid json".to_owned()),
            TEMPLATE_RENDER_VERIFICATION_FAILED,
            "JSON template rendered invalid output after checked composition. If it manually quotes a placeholder such as `\"{{ value }}\"`, migrate it to `{{ value }}` for sc-compose automatic JSON escaping, or declare `json_escape_mode: legacy` in the template frontmatter.",
            "invalid json",
        ),
    ] {
        assert!(error.is(code));
        assert_eq!(render(&error), format!("{detail}\n  Recovery: {hint}"));
        assert_eq!(ErrorWire::of(&error).cause.as_deref(), Some(cause));
    }
}
