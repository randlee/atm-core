#![cfg(test)]

use super::*;
use crate::{
    RetainedLogLevel, RetainedLogPolicy, TracingBridgeLayer, build_routed_retained_logger,
};
use atm_core::LogDestination;
use sc_observability_log::{
    AttachmentOptions, BridgeEventDecision, BridgeEventPolicy, BridgeOptions,
};
use tracing_subscriber::prelude::*;

struct Admit;
impl BridgeEventPolicy for Admit {
    fn decide(&self, _: &sc_observability_types::LogEvent) -> BridgeEventDecision {
        BridgeEventDecision::Admit
    }
}

pub(super) fn policy() -> RetainedLogPolicy {
    RetainedLogPolicy {
        rotation_max_bytes: 10 * 1024 * 1024,
        rotation_max_files: 5,
        retention_max_age: Duration::from_secs(7 * 86400),
        maintenance_cadence: Duration::from_secs(60),
        writer_shutdown_timeout: Duration::from_secs(1),
        maintenance_max_work_per_pass: Some(8),
    }
}

#[test]
fn roster_diagnostic_otel_fanout_revalidates_context() {
    let capture = Capture::default();
    let provider = SdkLoggerProvider::builder()
        .with_log_processor(SimpleLogProcessor::new(TestExporters(capture.clone())))
        .build();
    let root = tempfile::tempdir().unwrap();
    let logger = Arc::new(
        build_routed_retained_logger(
            "atm",
            &root.path().join("logs"),
            policy(),
            Some(RetainedLogLevel::Info),
            LogDestination::Otel,
            Some(provider.logger("atm.roster")),
        )
        .unwrap(),
    );
    let bridge = TracingBridgeLayer::new(logger.clone());
    tracing::subscriber::with_default(tracing_subscriber::registry().with(bridge), || {
        tracing::warn!(target: "atm_storage_rusqlite::roster_store", roster_diagnostic = "table=team_roster team=alpha agent=bad column=metadata_json error=token=secret");
        tracing::warn!(target: "elsewhere", roster_diagnostic = "UNRELATED_OTEL");
        tracing::warn!(target: "atm_storage_rusqlite::pending_nudge_store", roster_diagnostic = 9_u64);
    });
    logger.flush().unwrap();
    let logs = capture.logs.lock().unwrap();
    let text = format!("{logs:?}");
    assert!(text.contains("table=team_roster"));
    assert!(!text.contains("secret"));
    assert!(!text.contains("UNRELATED_OTEL"));
    assert_eq!(text.matches("roster_diagnostic").count(), 1);
}

#[test]
fn roster_diagnostic_direct_and_otel_bypass_are_filtered() {
    use sc_observability::v2::LogSink;
    use sc_observability_types::{
        ActionName, Level, LogEvent, ProcessIdentity, SchemaVersion, ServiceName, TargetCategory,
        Timestamp,
    };
    let capture = Capture::default();
    let provider = SdkLoggerProvider::builder()
        .with_log_processor(SimpleLogProcessor::new(TestExporters(capture.clone())))
        .build();
    let sink = crate::otel_logs::OtelLogSink::new(provider.logger("atm.roster.direct"));
    let event = |target: &str, level: Level, component: &str, value: serde_json::Value| {
        let mut fields = serde_json::Map::new();
        fields.insert("component".into(), component.into());
        fields.insert("roster_diagnostic".into(), value);
        LogEvent {
            version: SchemaVersion::new(sc_observability_types::OBSERVATION_ENVELOPE_VERSION)
                .unwrap(),
            timestamp: Timestamp::now_utc(),
            level,
            service: ServiceName::new("atm").unwrap(),
            target: TargetCategory::new(target).unwrap(),
            action: ActionName::new("tracing.event").unwrap(),
            message: None,
            identity: ProcessIdentity::default(),
            trace: None,
            request_id: None,
            correlation_id: None,
            outcome: None,
            diagnostic: None,
            state_transition: None,
            fields,
        }
    };
    for invalid in [
        event(
            "not.tracing",
            Level::Warn,
            "atm_storage_rusqlite::roster_store",
            "BAD_TARGET".into(),
        ),
        event(
            "atm.tracing",
            Level::Info,
            "atm_storage_rusqlite::roster_store",
            "BAD_LEVEL".into(),
        ),
        event(
            "atm.tracing",
            Level::Warn,
            "elsewhere",
            "BAD_COMPONENT".into(),
        ),
        event(
            "atm.tracing",
            Level::Warn,
            "atm_storage_rusqlite::roster_store",
            7.into(),
        ),
    ] {
        sink.write(&invalid).unwrap();
    }
    let root = tempfile::tempdir().unwrap();
    let logger = build_routed_retained_logger(
        "atm",
        &root.path().join("logs"),
        policy(),
        Some(RetainedLogLevel::Info),
        LogDestination::Otel,
        Some(provider.logger("atm.direct")),
    )
    .unwrap();
    let direct = event(
        "atm.tracing",
        Level::Warn,
        "atm_storage_rusqlite::roster_store",
        "BAD_DIRECT".into(),
    );
    let _ = logger.try_log(direct);
    logger.flush().unwrap();
    let text = format!("{:?}", capture.logs.lock().unwrap());
    for value in [
        "BAD_TARGET",
        "BAD_LEVEL",
        "BAD_COMPONENT",
        "BAD_DIRECT",
        "roster_diagnostic",
    ] {
        assert!(!text.contains(value), "unexpected {value}: {text}");
    }
}

#[test]
fn otel_and_both_routes_require_an_sdk_logger() {
    for destination in [LogDestination::Otel, LogDestination::Both] {
        let root = tempfile::tempdir().unwrap();
        let log_dir = root.path().join("logs");
        let result = build_routed_retained_logger(
            "atm",
            &log_dir,
            policy(),
            Some(RetainedLogLevel::Info),
            destination,
            None,
        );
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("{destination:?} must reject a missing SDK logger"),
        };

        assert!(
            error.is(atm_error::ATM_OBSERVABILITY_BOOTSTRAP_FAILED),
            "{destination:?}: {error}"
        );
        assert_eq!(
            error.fields().message.split('\n').next(),
            Some("OTel log destination requires a configured SDK logger"),
            "{destination:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_otel_both_route_once_filter_secrets_and_leave_caller_provider_alive() {
    for destination in [
        LogDestination::File,
        LogDestination::Otel,
        LogDestination::Both,
    ] {
        let receiver = Receiver::start(false).await;
        let log_before = receiver.capture.finished(Signal::Log);
        let setup =
            setup_success(&config(&receiver.endpoint), 64, receiver.capture.clone()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let log_dir = root.path().join("logs");
        let logger = Arc::new(
            build_routed_retained_logger(
                "atm",
                &log_dir,
                policy(),
                Some(RetainedLogLevel::Info),
                destination,
                Some(setup.logger.logger("atm.structured")),
            )
            .unwrap(),
        );
        let mut attachment = sc_observability_log::attach_logger(
            logger.0.clone(),
            AttachmentOptions::new(
                BridgeOptions {
                    default_action: sc_observability_types::ActionName::new("fixture.direct")
                        .unwrap(),
                    parse_bracket_action: true,
                },
                Arc::new(Admit),
            ),
        )
        .unwrap();
        let bridge = TracingBridgeLayer::new(logger.clone());
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(bridge));
        let subscriber = tracing::dispatcher::set_default(&dispatch);
        sc_observability_log::event!(name: "fixture.direct", target: "fixture.direct", sc_observability_log::Level::INFO, token = "raw-secret", "one direct macro");
        sc_observability_log::debug!(target: "fixture.filtered", "must not be exported");
        sc_observability_log::event!(name: "fixture.secret", target: "fixture.secret", sc_observability_log::Level::DEBUG, token = "raw-secret");
        tracing::warn!(target: "fixture.tracing", code = "FIXTURE_TRACING", token = "raw-secret", "one tracing input");
        tracing::warn!(name: "BatchSpanProcessor.Export.Error", target: "opentelemetry_sdk", error = "Bearer raw-secret");
        let flush = logger.clone();
        tokio::task::spawn_blocking(move || flush.flush())
            .await
            .unwrap()
            .unwrap();
        if destination != LogDestination::File {
            receiver
                .capture
                .wait("two log exports", || {
                    receiver.capture.logs.lock().unwrap().len() >= 2
                })
                .await;
            let logs = receiver.capture.logs.lock().unwrap();
            assert_eq!(
                logs.len(),
                2,
                "one record per selected OTel destination; no SDK recursion"
            );
            let text = format!("{logs:?}");
            assert!(!text.contains("raw-secret"));
            assert!(!text.contains("must not be exported"));
        }
        if destination != LogDestination::Otel {
            let text = std::fs::read_to_string(log_dir.join("atm.log.jsonl")).unwrap();
            let lines: Vec<serde_json::Value> = text
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(
                lines.len(),
                3,
                "two inputs plus one local-only SDK diagnostic"
            );
            assert!(!text.contains("raw-secret"));
            assert!(!text.contains("must not be exported"));
        } else {
            assert!(!log_dir.join("atm.log.jsonl").exists());
        }
        drop(subscriber);
        drop(dispatch);
        attachment.detach(Duration::from_secs(1)).unwrap();
        drop(attachment);
        let logger = Arc::try_unwrap(logger)
            .ok()
            .expect("all attachments released");
        tokio::task::spawn_blocking(move || logger.shutdown())
            .await
            .unwrap();
        let sdk_logger = setup.logger.logger("caller-still-owns-provider");
        let mut record = sdk_logger.create_log_record();
        record.set_body("after retained logger drop".into());
        sdk_logger.emit(record);
        shutdown(setup).await;
        if destination != LogDestination::File {
            receiver
                .capture
                .wait("successful routed log exports to finish", || {
                    receiver.capture.finished(Signal::Log) > log_before
                })
                .await;
        }
        let expected = if destination == LogDestination::File {
            1
        } else {
            3
        };
        assert_eq!(receiver.capture.logs.lock().unwrap().len(), expected);
        receiver.stop().await;
    }
}
