use atm_core::test_support::FakeEnvSource;
use tempfile::TempDir;

use super::{
    ATM_LOG_LEVEL_ENV, AtmObservabilityHealthState, CANONICAL_LOG_FILE_NAME, RetainedCommandEvent,
    RetainedLogLevel, RetainedLogOffer, RetainedLogPolicy, RetainedLogger,
    backend_retained_log_policy, build_retained_logger, logger_level_override_from,
    parse_logger_level, prepare_retained_log,
};
use sc_observability::LoggerConfig;
use sc_observability_types::{LogQuery, ServiceName};
use std::time::Duration;

#[test]
fn prepares_the_active_log_file() {
    let tempdir = TempDir::new().expect("tempdir");
    let log_dir = tempdir.path().join("logs");

    let active_log_path = prepare_retained_log(&log_dir).expect("prepare retained log");

    assert_eq!(active_log_path, log_dir.join("atm.log.jsonl"));
    assert!(active_log_path.is_file());
}

#[test]
fn retained_log_pruning_uses_controlled_file_times() {
    let tempdir = TempDir::new().expect("tempdir");
    let active_log_path = tempdir.path().join(CANONICAL_LOG_FILE_NAME);
    let retained_rotated_log_path = tempdir.path().join(format!("{CANONICAL_LOG_FILE_NAME}.1"));
    let stale_rotated_log_path = tempdir.path().join(format!("{CANONICAL_LOG_FILE_NAME}.2"));
    std::fs::write(&active_log_path, "active\n").expect("active log");
    std::fs::write(&retained_rotated_log_path, "retained\n").expect("retained rotated log");
    std::fs::write(&stale_rotated_log_path, "stale\n").expect("rotated log");
    // Windows only allows `set_modified` through a handle with write access
    // (FILE_WRITE_ATTRIBUTES); a read-only `File::open` handle is denied there.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&retained_rotated_log_path)
        .expect("open retained rotated log")
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(4_102_444_800))
        .expect("set fixed future modification time");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&stale_rotated_log_path)
        .expect("open rotated log")
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .expect("set controlled modification time");

    let atm_policy = RetainedLogPolicy {
        rotation_max_bytes: 4096,
        rotation_max_files: 5,
        retention_max_age: Duration::from_secs(60),
        maintenance_cadence: Duration::from_secs(60),
        writer_shutdown_timeout: Duration::from_secs(1),
        maintenance_max_work_per_pass: Some(5),
    };
    let backend_policy = backend_retained_log_policy(atm_policy);

    // `JsonlFileSink::open` performs the same maintenance pass as the logger
    // worker, without depending on its cadence or scheduling. The ATM mapping
    // must preserve the age. The fixed future mtime makes retention independent
    // of how long the test takes, while a zero-age mutation still fails during
    // ATM policy conversion.
    let _sink = sc_observability::JsonlFileSink::open(active_log_path, backend_policy)
        .expect("synchronous retained-log maintenance");

    assert!(
        !stale_rotated_log_path.exists(),
        "maintenance must remove a rotated file older than the retention age"
    );
    assert!(
        retained_rotated_log_path.exists(),
        "maintenance must retain a rotated file with a fixed future mtime"
    );
}

#[test]
fn backend_retained_log_policy_preserves_production_values() {
    let atm_policy = RetainedLogPolicy {
        rotation_max_bytes: 10 * 1024 * 1024,
        rotation_max_files: 5,
        retention_max_age: Duration::from_secs(7 * 24 * 60 * 60),
        maintenance_cadence: Duration::from_secs(60),
        writer_shutdown_timeout: Duration::from_secs(1),
        maintenance_max_work_per_pass: Some(5),
    };

    let backend_policy = backend_retained_log_policy(atm_policy);

    assert_eq!(
        backend_policy.rotation_max_bytes.as_u64(),
        atm_policy.rotation_max_bytes
    );
    assert_eq!(
        backend_policy.rotation_max_files.as_usize(),
        atm_policy.rotation_max_files
    );
    assert_eq!(
        backend_policy.retention_max_age.as_duration(),
        atm_policy.retention_max_age
    );
    assert_eq!(
        backend_policy.maintenance_cadence.as_duration(),
        atm_policy.maintenance_cadence
    );
    assert_eq!(
        backend_policy.writer_shutdown_timeout.as_duration(),
        atm_policy.writer_shutdown_timeout
    );
    assert_eq!(
        backend_policy.maintenance_max_work_per_pass,
        atm_policy.maintenance_max_work_per_pass
    );
}

#[test]
fn retained_logger_bootstrap_error_preserves_historical_json_without_cause() {
    let daemon_error = super::map_retained_logger_error("synthetic initialization failure");
    let historical = atm_error::atm_observability_bootstrap_failed(
        "failed to initialize shared daemon observability logger",
    );

    assert!(std::error::Error::source(&daemon_error).is_none());
    assert_eq!(
        serde_json::to_string(&atm_error::ErrorWire::of(&daemon_error)).expect("daemon error JSON"),
        serde_json::to_string(&atm_error::ErrorWire::of(&historical))
            .expect("historical error JSON")
    );
}

#[test]
fn rejects_invalid_log_levels_with_the_exact_override_name() {
    let error = parse_logger_level("loud").expect_err("invalid level");

    assert!(error.is(atm_error::ATM_OBSERVABILITY_BOOTSTRAP_FAILED));
    assert!(
        error
            .fields()
            .message
            .contains("invalid ATM_LOG value `loud`")
    );
}

#[test]
fn parses_every_supported_level_case_insensitively() {
    let cases = [
        ("TRACE", RetainedLogLevel::Trace),
        ("debug", RetainedLogLevel::Debug),
        (" info ", RetainedLogLevel::Info),
        ("Warn", RetainedLogLevel::Warn),
        ("error", RetainedLogLevel::Error),
        ("off", RetainedLogLevel::Off),
    ];

    for (value, expected) in cases {
        assert_eq!(
            parse_logger_level(value).expect("supported level"),
            Some(expected),
            "value={value}"
        );
    }
}

#[test]
fn treats_blank_overrides_as_absent() {
    assert_eq!(parse_logger_level("   ").expect("blank override"), None);
}

#[test]
fn reads_the_override_from_the_supplied_environment() {
    let env = FakeEnvSource::new([(ATM_LOG_LEVEL_ENV, Some("debug"))]);

    assert_eq!(
        logger_level_override_from(&env).expect("override"),
        Some(RetainedLogLevel::Debug)
    );
    assert_eq!(
        logger_level_override_from(&FakeEnvSource::empty()).expect("no override"),
        None
    );
}

#[test]
fn atm_adapter_logger_contract_includes_query_records() {
    let tempdir = TempDir::new().expect("tempdir");
    let log_dir = tempdir.path().join("logs");
    let policy = RetainedLogPolicy {
        rotation_max_bytes: 4096,
        rotation_max_files: 2,
        retention_max_age: Duration::from_secs(60),
        maintenance_cadence: Duration::from_secs(60),
        writer_shutdown_timeout: Duration::from_secs(2),
        maintenance_max_work_per_pass: Some(4),
    };
    let logger = build_retained_logger("atm", &log_dir, policy, None)
        .expect("published 1.4.0 logger configuration");

    let health = logger
        .health_at(log_dir.join(CANONICAL_LOG_FILE_NAME))
        .expect("health projection");
    assert!(matches!(
        health.logging_state,
        AtmObservabilityHealthState::Healthy
    ));
    assert!(
        health
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("writer_state=running"))
    );

    let accepted = logger
        .try_log_command(RetainedCommandEvent {
            target: "atm.test",
            action: "qualification",
            outcome: "ok",
            code: None,
        })
        .expect("log admission");
    assert_eq!(accepted, RetainedLogOffer::Accepted);
    logger.flush().expect("flush");

    let queue_full = RetainedLogger::force_queue_full_for_test(|| {
        logger.try_log_command(RetainedCommandEvent {
            target: "atm.test",
            action: "qualification",
            outcome: "ok",
            code: None,
        })
    })
    .expect("queue-full admission");
    assert_eq!(queue_full, RetainedLogOffer::QueueFull);
    let query_logger = RetainedLogger(
        sc_observability::v2::Logger::builder(LoggerConfig::default_for(
            ServiceName::new("atm").expect("service"),
            tempdir.path().join("query"),
        ))
        .expect("published canonical builder")
        .build()
        .expect("typed query logger")
        .into(),
    );
    let admitted = query_logger
        .try_log_command(RetainedCommandEvent {
            target: "atm.query",
            action: "qualification",
            outcome: "ok",
            code: Some("ATM_QUERY_CONTRACT"),
        })
        .expect("query record admission");
    assert_eq!(admitted, RetainedLogOffer::Accepted);
    // Flush waits for the writer to process all previously admitted records.
    query_logger.flush().expect("query record flush");
    let snapshot = query_logger
        .query(&LogQuery::default())
        .expect("query record");
    assert_eq!(snapshot.events.len(), 1);
    assert_eq!(
        snapshot.events[0]
            .fields
            .get("code")
            .and_then(|value| value.as_str()),
        Some("ATM_QUERY_CONTRACT")
    );
    let _ = query_logger.shutdown();
}

#[test]
fn typed_facade_rejects_invalid_admission_and_keeps_queue_full_distinct() {
    let tempdir = TempDir::new().expect("tempdir");
    let policy = RetainedLogPolicy {
        rotation_max_bytes: 4096,
        rotation_max_files: 2,
        retention_max_age: Duration::from_secs(60),
        maintenance_cadence: Duration::from_secs(60),
        writer_shutdown_timeout: Duration::from_secs(2),
        maintenance_max_work_per_pass: Some(4),
    };
    let logger = build_retained_logger("atm", tempdir.path(), policy, None).expect("logger");
    let invalid = logger
        .try_log_command(RetainedCommandEvent {
            target: "atm.test",
            action: "",
            outcome: "ok",
            code: None,
        })
        .expect_err("invalid action must be rejected");
    assert_eq!(invalid.code(), atm_error::ATM_OBSERVABILITY_EMIT_FAILED);
    let queue_full = RetainedLogger::force_queue_full_for_test(|| {
        logger.try_log_command(RetainedCommandEvent {
            target: "atm.test",
            action: "qualification",
            outcome: "ok",
            code: None,
        })
    })
    .expect("queue-full admission");
    assert_eq!(queue_full, RetainedLogOffer::QueueFull);
    let _ = logger.shutdown();
}

#[test]
fn rejected_offer_surfaces_a_validated_diagnostic_code() {
    let diagnostic_code =
        atm_core::observability::diagnostic_code("SC_TEST_REJECTED").expect("valid code");
    let offer = RetainedLogOffer::Rejected { diagnostic_code };
    let RetainedLogOffer::Rejected { diagnostic_code } = offer else {
        panic!("expected rejected offer");
    };
    assert_eq!(diagnostic_code.as_str(), "SC_TEST_REJECTED");
}
