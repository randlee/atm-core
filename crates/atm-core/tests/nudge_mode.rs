//! L2.2/L2.5 coverage: `NudgeMode::Deferred` suppresses the immediate
//! receiver dispatch and sets exactly one durable queue marker via
//! the async router's blocking marker seam; `NudgeMode::Immediate` is byte-identical to the
//! pre-AQ1 dispatch; a duplicate (idempotent) write never sets a second
//! marker.

use std::sync::Arc;

use atm_core::boundary::{
    MemberKey, NudgeKind, PostSendBuiltInTarget, RosterHarness, RosterMemberKind,
    built_in_nudge_template_kind_from_post_send_event,
};
use atm_core::nudge_dispatch::{
    load_received_hook_dispatch_message, rebuild_received_hook_dispatch,
};
use atm_core::observability::NullObservability;
use atm_core::schema::AtmMessageId;
use atm_core::send::{
    NudgeMode, SendMessageSource, WriteRequest, prepare_write_with_runtime, write_mail_with_runtime,
};
use atm_core::types::{AgentName, IsoTimestamp, ModelName, PaneId, TaskId, TeamName};
use atm_storage::testing::DummyPendingNudgeStore;
use sc_error::Error;

#[derive(Default)]
struct InMemoryAsyncStore;

impl atm_storage::contract::sealed::Sealed for InMemoryAsyncStore {}

impl atm_storage::MessageStore for InMemoryAsyncStore {
    fn save_message(&self, _message: &atm_storage::Message) -> Result<(), Error> {
        Ok(())
    }

    fn admit_message_with_provenance(
        &self,
        _message: &atm_storage::Message,
        _provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, Error> {
        // This fixture deliberately models a successful, non-persisting
        // admission. It cannot create task-ledger rows, so task-linked async
        // writes have no queue position to project into their dispatch.
        Ok(atm_storage::CommittedTaskWrite {
            operation: Ok(atm_storage::MessageAdmissionOutcome::passive(None)),
            task_events: Vec::new(),
        })
    }

    fn save_messages_atomically(&self, _messages: &[atm_storage::Message]) -> Result<(), Error> {
        Ok(())
    }

    fn load_message(
        &self,
        _key: &atm_storage::MessageKey,
    ) -> Result<Option<atm_storage::Message>, Error> {
        Ok(None)
    }

    fn list_messages(
        &self,
        _query: &atm_storage::MessageQuery,
    ) -> Result<Vec<atm_storage::Message>, Error> {
        Ok(Vec::new())
    }

    fn delete_message(&self, _key: &atm_storage::MessageKey) -> Result<(), Error> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl atm_storage::AsyncMessageStore for InMemoryAsyncStore {
    async fn admit_message_with_provenance_async(
        &self,
        message: atm_storage::Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, Error> {
        atm_storage::MessageStore::admit_message_with_provenance(self, &message, provenance)
    }
}

/// Minimal executor matching the core's async admission tests. This fixture's
/// in-memory async store never yields, so no Tokio runtime is needed.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    const MAX_POLLS: usize = 1_000;
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    for _ in 0..MAX_POLLS {
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(output) => return output,
            std::task::Poll::Pending => std::thread::yield_now(),
        }
    }
    panic!("future did not resolve synchronously within {MAX_POLLS} polls");
}

fn setup() -> (
    tempfile::TempDir,
    atm_core::LocalServiceRuntime,
    Arc<DummyPendingNudgeStore>,
    TeamName,
) {
    setup_with_store(false)
}

fn setup_with_store(
    fail_mark_pending: bool,
) -> (
    tempfile::TempDir,
    atm_core::LocalServiceRuntime,
    Arc<DummyPendingNudgeStore>,
    TeamName,
) {
    let team: TeamName = "test-team".parse().expect("team");
    setup_with_roster(
        fail_mark_pending,
        vec![
            roster_member(&team, "sender", None),
            roster_member(
                &team,
                "recipient",
                Some(PaneId::from_cli("%9").expect("pane")),
            ),
        ],
        false,
    )
}

fn setup_with_roster(
    fail_mark_pending: bool,
    members: Vec<atm_core::boundary::RosterEntry>,
    register_graft: bool,
) -> (
    tempfile::TempDir,
    atm_core::LocalServiceRuntime,
    Arc<DummyPendingNudgeStore>,
    TeamName,
) {
    let root = tempfile::tempdir().expect("temp root");
    let assembly = atm_runtime_test_support::open_isolated_sqlite_boundary(root.path())
        .expect("sqlite runtime");
    let async_store = Arc::new(InMemoryAsyncStore);
    let recording_store = DummyPendingNudgeStore::default();
    let recording_store = if fail_mark_pending {
        recording_store.with_mark_failure(
            atm_error::atm_mailbox_write_failed("pending nudge test store rejected marker"),
            usize::MAX,
        )
    } else {
        recording_store
    };
    let recording_store = Arc::new(recording_store);
    let mut runtime = assembly
        .service_runtime
        .with_async_message_store(async_store)
        .with_pending_nudge_store(recording_store.clone());
    let team: TeamName = "test-team".parse().expect("team");
    if register_graft {
        let endpoint_store = atm_runtime_test_support::open_graft_receiver_endpoint_store(
            root.path().join("runtime").join("mail.sqlite3"),
        )
        .expect("graft endpoint store");
        endpoint_store
            .register(
                &atm_storage::GraftReceiverRegistration {
                    team: team.clone(),
                    agent: "graft-recipient".parse().expect("graft recipient"),
                    endpoint: "127.0.0.1:9".parse().expect("endpoint"),
                    capability: atm_core::local_http::LocalCapability::generate()
                        .expect("capability"),
                    owner_generation: atm_storage::OwnerGeneration::new(
                        "01J00000000000000000000000",
                    )
                    .expect("owner generation"),
                },
                IsoTimestamp::now().into_inner(),
            )
            .expect("register graft recipient");
        runtime = runtime.with_graft_receiver_endpoint_store(endpoint_store);
    }
    runtime
        .shared_roster_store_arc()
        .save_roster(&atm_storage::RosterSnapshot {
            team_name: team.clone(),
            members,
            refreshed_at: None,
        })
        .expect("seed roster");
    (root, runtime, recording_store, team)
}

fn roster_member(
    team: &TeamName,
    agent: &str,
    pane_id: Option<PaneId>,
) -> atm_core::boundary::RosterEntry {
    atm_core::boundary::RosterEntry {
        harness_session: None,
        team_name: team.clone(),
        agent_name: agent.parse().expect("agent"),
        member_kind: RosterMemberKind::Permanent,
        harness: RosterHarness::PythonGraft,
        agent_type: atm_core::schema::AgentType::default(),
        model: ModelName::default(),
        recipient_pane_id: pane_id,
        metadata_json: serde_json::Map::new(),
    }
}

fn herdr_roster_member(team: &TeamName, agent: &str) -> atm_core::boundary::RosterEntry {
    let mut metadata = atm_core::delivery_channel::test_backend_type_metadata("herdr");
    metadata.insert("herdrSession".to_owned(), serde_json::json!("ax1-herdr"));
    atm_core::boundary::RosterEntry {
        harness_session: None,
        team_name: team.clone(),
        agent_name: agent.parse().expect("agent"),
        member_kind: RosterMemberKind::Permanent,
        harness: RosterHarness::CodexCli,
        agent_type: atm_core::schema::AgentType::default(),
        model: ModelName::default(),
        recipient_pane_id: None,
        metadata_json: metadata,
    }
}

fn graft_roster_member(team: &TeamName) -> atm_core::boundary::RosterEntry {
    roster_member(team, "graft-recipient", None)
}

fn write_request(
    home_dir: &std::path::Path,
    team: &TeamName,
    nudge_mode: NudgeMode,
    message_id: AtmMessageId,
    timestamp: IsoTimestamp,
) -> WriteRequest {
    write_request_for(
        home_dir,
        team,
        "recipient",
        WriteRequestOptions {
            nudge_mode,
            requires_ack: false,
            task_id: None,
        },
        message_id,
        timestamp,
    )
}

struct WriteRequestOptions {
    nudge_mode: NudgeMode,
    requires_ack: bool,
    task_id: Option<TaskId>,
}

fn write_request_for(
    home_dir: &std::path::Path,
    team: &TeamName,
    recipient: &str,
    options: WriteRequestOptions,
    message_id: AtmMessageId,
    timestamp: IsoTimestamp,
) -> WriteRequest {
    WriteRequest::new(
        home_dir.to_path_buf(),
        home_dir.to_path_buf(),
        "sender".parse::<AgentName>().expect("sender"),
        &format!("{recipient}@{team}"),
        team.clone(),
        SendMessageSource::Inline("nudge mode fixture".to_owned()),
        None,
        options.requires_ack,
        options.task_id,
        false,
    )
    .expect("write request")
    .with_nudge_mode(options.nudge_mode)
    .with_origin_metadata(message_id, timestamp)
}

fn task_write_request(
    home_dir: &std::path::Path,
    team: &TeamName,
    nudge_mode: NudgeMode,
    message_id: AtmMessageId,
    timestamp: IsoTimestamp,
) -> WriteRequest {
    write_request_for(
        home_dir,
        team,
        "recipient",
        WriteRequestOptions {
            nudge_mode,
            requires_ack: false,
            task_id: Some("task-ax1".parse::<TaskId>().expect("task id")),
        },
        message_id,
        timestamp,
    )
}

#[test]
fn deferred_write_suppresses_dispatch_and_sets_exactly_one_marker() {
    let (root, runtime, recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let message_id = AtmMessageId::new();
    let timestamp = IsoTimestamp::now();

    let request = write_request(&home_dir, &team, NudgeMode::Deferred, message_id, timestamp);
    let mut prepared =
        prepare_write_with_runtime(request, &NullObservability, &runtime).expect("prepare write");
    let dispatches = prepared
        .build_received_hook_dispatches(&runtime)
        .expect("dispatches");
    assert!(
        dispatches.is_empty(),
        "a deferred write must suppress its immediate receiver dispatch"
    );

    prepared
        .finish(&runtime, &NullObservability)
        .expect("finish");
    let _ = prepared.mark_pending_if_deferred(&runtime);
    assert_eq!(
        recording_store.mark_pending_call_count(),
        1,
        "finishing a newly persisted deferred write must set exactly one queue marker"
    );
}

/// AQ2.5 AC3: a deferred write to a bare-CLI recipient must retain the
/// queue-pull dispatch so the daemon can append the message to its RAM FIFO.
#[test]
fn deferred_bare_cli_write_builds_queue_pull_dispatch() {
    let (root, runtime, _recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    runtime
        .shared_roster_store_arc()
        .save_roster(&atm_storage::RosterSnapshot {
            team_name: team.clone(),
            members: vec![
                roster_member(&team, "sender", None),
                roster_member(&team, "recipient", None),
            ],
            refreshed_at: None,
        })
        .expect("seed bare-CLI roster");

    let request = write_request(
        &home_dir,
        &team,
        NudgeMode::Deferred,
        AtmMessageId::new(),
        IsoTimestamp::now(),
    );
    let prepared =
        prepare_write_with_runtime(request, &NullObservability, &runtime).expect("prepare write");
    let dispatches = prepared
        .build_received_hook_dispatches(&runtime)
        .expect("dispatches");

    assert_eq!(
        dispatches.len(),
        1,
        "bare-CLI deferred writes need one queue handoff"
    );
    assert!(matches!(
        dispatches[0].target,
        atm_core::boundary::PostSendBuiltInTarget::QueuePull(_)
    ));
    assert_eq!(dispatches[0].kind, atm_core::boundary::NudgeKind::Queue);
}

/// AQ2.5 AC3: an immediate (steer-kind) write to a bare-CLI recipient must
/// use the same QueuePull handoff so the Stop hook can drain it with the
/// other steer-kind FIFO entries.
#[test]
fn steer_bare_cli_write_builds_queue_pull_dispatch() {
    let (root, runtime, _recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    runtime
        .shared_roster_store_arc()
        .save_roster(&atm_storage::RosterSnapshot {
            team_name: team.clone(),
            members: vec![
                roster_member(&team, "sender", None),
                roster_member(&team, "recipient", None),
            ],
            refreshed_at: None,
        })
        .expect("seed bare-CLI roster");

    let request = write_request(
        &home_dir,
        &team,
        NudgeMode::Immediate,
        AtmMessageId::new(),
        IsoTimestamp::now(),
    );
    let prepared =
        prepare_write_with_runtime(request, &NullObservability, &runtime).expect("prepare write");
    let dispatches = prepared
        .build_received_hook_dispatches(&runtime)
        .expect("dispatches");

    assert_eq!(
        dispatches.len(),
        1,
        "bare-CLI steer writes need one FIFO handoff"
    );
    assert!(matches!(
        dispatches[0].target,
        atm_core::boundary::PostSendBuiltInTarget::QueuePull(_)
    ));
    assert_eq!(dispatches[0].kind, atm_core::boundary::NudgeKind::Steer);
}

#[test]
fn immediate_write_dispatch_is_unchanged_and_sets_no_marker() {
    let (root, runtime, recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let message_id = AtmMessageId::new();
    let timestamp = IsoTimestamp::now();

    let request = write_request(
        &home_dir,
        &team,
        NudgeMode::Immediate,
        message_id,
        timestamp,
    );
    let mut prepared =
        prepare_write_with_runtime(request, &NullObservability, &runtime).expect("prepare write");
    let dispatches = prepared
        .build_received_hook_dispatches(&runtime)
        .expect("dispatches");
    assert_eq!(
        dispatches.len(),
        1,
        "an immediate write must retain its historical single receiver dispatch"
    );
    assert!(matches!(
        dispatches[0].target,
        PostSendBuiltInTarget::LocalSteer(_)
    ));

    prepared
        .finish(&runtime, &NullObservability)
        .expect("finish");
    let _ = prepared.mark_pending_if_deferred(&runtime);
    assert_eq!(
        recording_store.mark_pending_call_count(),
        0,
        "an immediate write must never set a durable queue marker"
    );
}

#[test]
fn duplicate_deferred_write_sets_no_second_marker() {
    let (root, runtime, recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let message_id = AtmMessageId::new();
    let timestamp = IsoTimestamp::now();

    for _ in 0..2 {
        let request = write_request(&home_dir, &team, NudgeMode::Deferred, message_id, timestamp);
        let mut prepared = prepare_write_with_runtime(request, &NullObservability, &runtime)
            .expect("prepare write");
        prepared
            .build_received_hook_dispatches(&runtime)
            .expect("dispatches");
        prepared
            .finish(&runtime, &NullObservability)
            .expect("finish");
        let _ = prepared.mark_pending_if_deferred(&runtime);
    }

    assert_eq!(
        recording_store.mark_pending_call_count(),
        1,
        "an idempotent duplicate write must not set a second queue marker"
    );
}

/// QM40v2-I1 regression: the synchronous public write API
/// (`write_mail_with_runtime`) must set the durable queue marker for a
/// newly persisted `NudgeMode::Deferred` write on its own, since it has no
/// async router to schedule `mark_pending_if_deferred` separately.
#[test]
fn sync_write_mail_with_runtime_sets_marker_for_deferred_write() {
    let (root, runtime, recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let message_id = AtmMessageId::new();
    let timestamp = IsoTimestamp::now();

    let request = write_request(&home_dir, &team, NudgeMode::Deferred, message_id, timestamp);
    write_mail_with_runtime(request, &NullObservability, &runtime).expect("write mail");

    assert_eq!(
        recording_store.mark_pending_call_count(),
        1,
        "the synchronous write API must set exactly one queue marker for a \
         newly persisted deferred write"
    );
}

/// Companion to the above: an immediate write through the same synchronous
/// entry point must never set a queue marker.
#[test]
fn sync_write_mail_with_runtime_sets_no_marker_for_immediate_write() {
    let (root, runtime, recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let message_id = AtmMessageId::new();
    let timestamp = IsoTimestamp::now();

    let request = write_request(
        &home_dir,
        &team,
        NudgeMode::Immediate,
        message_id,
        timestamp,
    );
    write_mail_with_runtime(request, &NullObservability, &runtime).expect("write mail");

    assert_eq!(
        recording_store.mark_pending_call_count(),
        0,
        "an immediate write through the synchronous entry point must never \
         set a durable queue marker"
    );
}

#[test]
fn failing_marker_store_does_not_fail_the_deferred_write() {
    let (root, runtime, failing_store, team) = setup_with_store(true);
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let request = write_request(
        &home_dir,
        &team,
        NudgeMode::Deferred,
        AtmMessageId::new(),
        IsoTimestamp::now(),
    );
    let mut prepared =
        prepare_write_with_runtime(request, &NullObservability, &runtime).expect("prepare write");

    prepared
        .finish(&runtime, &NullObservability)
        .expect("a marker failure must not fail durable write");
    let _ = prepared.mark_pending_if_deferred(&runtime);

    assert_eq!(
        failing_store.mark_pending_call_count(),
        1,
        "the failing store double must exercise the marker error path"
    );
}

#[test]
fn task_tagged_sync_prepare_forces_immediate_mode() {
    let (root, runtime, _recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let request = task_write_request(
        &home_dir,
        &team,
        NudgeMode::Immediate,
        AtmMessageId::new(),
        IsoTimestamp::now(),
    );

    let prepared =
        prepare_write_with_runtime(request, &NullObservability, &runtime).expect("prepare write");
    // BB.5: a task-linked send is immediate, never deferred (crates/atm-core/src/send/mod.rs:381)
    assert_eq!(
        prepared.outbound_request().nudge_mode,
        NudgeMode::Immediate,
        "task-tagged sync writes are written immediately"
    );
}

#[test]
fn task_tagged_async_prepare_forces_immediate_mode() {
    let (root, runtime, _recording_store, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let request = task_write_request(
        &home_dir,
        &team,
        NudgeMode::Immediate,
        AtmMessageId::new(),
        IsoTimestamp::now(),
    );

    let source_preflight = atm_core::send::preflight_write_source_request(&runtime, &request)
        .expect("preflight async write source");
    let prepared = block_on(atm_core::send::prepare_write_with_preflight_async_runtime(
        request,
        &NullObservability,
        &runtime,
        source_preflight,
    ))
    .expect("commit async write")
    .operation
    .expect("prepare async write");
    // BB.5: the async prepare path selects the same immediate mode (crates/atm-core/src/send/mod.rs:381)
    assert_eq!(
        prepared.outbound_request().nudge_mode,
        NudgeMode::Immediate,
        "task-tagged async writes are written immediately"
    );
}

fn assert_local_target(dispatch: &atm_core::boundary::BuiltInPostSendDispatch, herdr: bool) {
    if herdr {
        assert!(matches!(
            dispatch.target,
            PostSendBuiltInTarget::LocalSteer(atm_core::boundary::LocalSteerTarget::Herdr(_))
        ));
    } else {
        assert!(matches!(
            dispatch.target,
            PostSendBuiltInTarget::LocalSteer(atm_core::boundary::LocalSteerTarget::Tmux(_))
        ));
    }
}

fn assert_herdr_rendered_default(
    dispatch: &atm_core::boundary::BuiltInPostSendDispatch,
    expected_kind: atm_core::boundary::BuiltInNudgeTemplateKind,
) {
    let PostSendBuiltInTarget::LocalSteer(atm_core::boundary::LocalSteerTarget::Herdr(target)) =
        &dispatch.target
    else {
        panic!("expected Herdr target");
    };
    assert_eq!(dispatch.event.sender_team, dispatch.event.recipient_team);
    assert!(dispatch.event.sender_host.is_none());
    let expected = atm_core::send::default_template(expected_kind)
        .replace("{{from}}", dispatch.event.sender.as_str())
        .replace("{{message_id}}", &dispatch.event.message_id.to_string())
        .replace("{{description}}", &dispatch.event.description)
        .replace(
            "{{task_id}}",
            dispatch
                .event
                .task_id
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default()
                .as_str(),
        )
        // BB.5: the task_queued template also carries the landed queue
        // position (crates/atm-core/src/send/nudge_template.rs:135).
        .replace("{{position}}", &queued_position_text(dispatch));
    assert_eq!(target.rendered_nudge, expected);
}

/// Renders the `{{position}}` placeholder exactly as the production value
/// map does: the landed position for a `Queued` transition, otherwise empty
/// (`crates/atm-core/src/send/nudge_template.rs:69`).
fn queued_position_text(dispatch: &atm_core::boundary::BuiltInPostSendDispatch) -> String {
    match dispatch.event.task_transition {
        Some(atm_core::boundary::TaskTransition::Queued { position }) => position.to_string(),
        _ => String::new(),
    }
}

fn assert_local_matrix(herdr: bool) {
    let team: TeamName = "test-team".parse().expect("team");
    let recipient = if herdr {
        herdr_roster_member(&team, "recipient")
    } else {
        roster_member(
            &team,
            "recipient",
            Some(PaneId::from_cli("%9").expect("pane")),
        )
    };
    let (root, runtime, recording_store, _) = setup_with_roster(
        false,
        vec![roster_member(&team, "sender", None), recipient],
        false,
    );
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");

    let immediate = |requires_ack, expected_kind| {
        let mut prepared = prepare_write_with_runtime(
            write_request_for(
                &home_dir,
                &team,
                "recipient",
                WriteRequestOptions {
                    nudge_mode: NudgeMode::Immediate,
                    requires_ack,
                    task_id: None,
                },
                AtmMessageId::new(),
                IsoTimestamp::now(),
            ),
            &NullObservability,
            &runtime,
        )
        .expect("prepare immediate write");
        let dispatches = prepared
            .build_received_hook_dispatches(&runtime)
            .expect("build immediate dispatch");
        assert_eq!(dispatches.len(), 1);
        assert_local_target(&dispatches[0], herdr);
        if herdr {
            assert_herdr_rendered_default(&dispatches[0], expected_kind);
        }
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(
                &dispatches[0].event,
                dispatches[0].kind,
            ),
            expected_kind,
        );
        prepared
            .finish(&runtime, &NullObservability)
            .expect("finish immediate write");
    };
    immediate(
        false,
        atm_core::boundary::BuiltInNudgeTemplateKind::Delivery,
    );
    immediate(
        true,
        atm_core::boundary::BuiltInNudgeTemplateKind::DeliveryAck,
    );

    let queued = |requires_ack, expected_kind| {
        let message_id = AtmMessageId::new();
        let mut prepared = prepare_write_with_runtime(
            write_request_for(
                &home_dir,
                &team,
                "recipient",
                WriteRequestOptions {
                    nudge_mode: NudgeMode::Deferred,
                    requires_ack,
                    task_id: None,
                },
                message_id,
                IsoTimestamp::now(),
            ),
            &NullObservability,
            &runtime,
        )
        .expect("prepare queued write");
        assert!(
            prepared
                .build_received_hook_dispatches(&runtime)
                .expect("deferred local dispatch")
                .is_empty()
        );
        prepared
            .finish(&runtime, &NullObservability)
            .expect("finish queued write");
        prepared
            .mark_pending_if_deferred(&runtime)
            .expect("mark queued write");
        let member = MemberKey::new(team.clone(), "recipient".parse().expect("recipient"));
        let message = load_received_hook_dispatch_message(&runtime, &member, message_id)
            .expect("load queued message")
            .expect("queued message belongs to recipient");
        let dispatch = rebuild_received_hook_dispatch(
            &runtime,
            &member,
            message_id,
            NudgeKind::Queue,
            &message,
        )
        .expect("rebuild queued dispatch")
        .expect("queued dispatch");
        assert_local_target(&dispatch, herdr);
        if herdr {
            assert_herdr_rendered_default(&dispatch, expected_kind);
        }
        assert_eq!(dispatch.kind, NudgeKind::Queue);
        assert!(dispatch.event.task_id.is_none());
        assert_eq!(dispatch.event.task_transition, None);
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&dispatch.event, dispatch.kind),
            expected_kind,
        );
    };
    queued(false, atm_core::boundary::BuiltInNudgeTemplateKind::Queue);
    queued(true, atm_core::boundary::BuiltInNudgeTemplateKind::QueueAck);

    // BB.5: an assignment is written immediately and its one write-time
    // dispatch is the `task_queued` line carrying the landed queue position;
    // nothing is queued and no marker is written
    // (crates/atm-core/src/send/mod.rs:381).
    let assignment = |mode, expected_position: u32| {
        let task_id: TaskId = "task-ax1".parse().expect("task id");
        let mut prepared = prepare_write_with_runtime(
            write_request_for(
                &home_dir,
                &team,
                "recipient",
                WriteRequestOptions {
                    nudge_mode: mode,
                    requires_ack: false,
                    task_id: Some(task_id.clone()),
                },
                AtmMessageId::new(),
                IsoTimestamp::now(),
            ),
            &NullObservability,
            &runtime,
        )
        .expect("prepare assignment write");
        // BB.5: a task-linked send is immediate whatever the caller asked for
        // (crates/atm-core/src/send/mod.rs:381).
        assert_eq!(
            prepared.outbound_request().nudge_mode,
            NudgeMode::Immediate,
            "assignments are immediate for every local backend"
        );
        // BB.5: the write-time planner emits the assignment dispatch itself
        // instead of suppressing it for a later queue claim
        // (crates/atm-core/src/write/pipeline.rs:268).
        let dispatches = prepared
            .build_received_hook_dispatches(&runtime)
            .expect("immediate assignment dispatch");
        assert_eq!(dispatches.len(), 1, "one line per assignment");
        let dispatch = &dispatches[0];
        assert_local_target(dispatch, herdr);
        // BB.5: an immediate dispatch carries the steer kind
        // (crates/atm-core/src/send/hook.rs:131).
        assert_eq!(dispatch.kind, NudgeKind::Steer);
        assert_eq!(dispatch.event.task_id, Some(task_id));
        // BB.5: every assignment carries its landed queue position
        // (crates/atm-core/src/delivery_plan.rs:88).
        assert_eq!(
            dispatch.event.task_transition,
            Some(atm_core::boundary::TaskTransition::Queued {
                position: expected_position
            }),
        );
        // BB.5: a `Queued` transition selects the task_queued template
        // (crates/atm-core/src/boundary/mod.rs:163).
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&dispatch.event, dispatch.kind),
            atm_core::boundary::BuiltInNudgeTemplateKind::TaskQueued,
        );
        if herdr {
            assert_herdr_rendered_default(
                dispatch,
                atm_core::boundary::BuiltInNudgeTemplateKind::TaskQueued,
            );
        }
        prepared
            .finish(&runtime, &NullObservability)
            .expect("finish assignment write");
        // BB.5: the marker seam is a no-op for an immediate write, so an
        // assignment leaves no pending-nudge marker behind
        // (crates/atm-core/src/write/pipeline.rs:138).
        prepared
            .mark_pending_if_deferred(&runtime)
            .expect("marker seam is a no-op for an assignment");
    };
    assignment(NudgeMode::Immediate, 1);
    assignment(NudgeMode::Deferred, 1);

    // BB.5: only the two ordinary deferred writes above set a marker; neither
    // assignment does (crates/atm-core/src/write/pipeline.rs:138).
    assert_eq!(
        recording_store.mark_pending_call_count(),
        2,
        "only a deferred non-task write sets a durable marker"
    );
}

#[test]
fn actual_dispatch_matrix_covers_tmux_and_herdr_members() {
    assert_local_matrix(false);
    assert_local_matrix(true);
}

fn assert_graft_assignment_dispatch(async_path: bool) {
    let team: TeamName = "test-team".parse().expect("team");
    let (root, runtime, _recording_store, _) = setup_with_roster(
        false,
        vec![
            roster_member(&team, "sender", None),
            graft_roster_member(&team),
        ],
        true,
    );
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let message_id = AtmMessageId::new();
    let request = write_request_for(
        &home_dir,
        &team,
        "graft-recipient",
        WriteRequestOptions {
            nudge_mode: NudgeMode::Immediate,
            requires_ack: false,
            task_id: Some("task-ax1".parse().expect("task id")),
        },
        message_id,
        IsoTimestamp::now(),
    );
    let mut prepared = if async_path {
        let source_preflight = atm_core::send::preflight_write_source_request(&runtime, &request)
            .expect("preflight async graft task write source");
        block_on(atm_core::send::prepare_write_with_preflight_async_runtime(
            request,
            &NullObservability,
            &runtime,
            source_preflight,
        ))
        .expect("commit async graft task write")
        .operation
        .expect("prepare async graft task write")
    } else {
        prepare_write_with_runtime(request, &NullObservability, &runtime)
            .expect("prepare sync graft task write")
    };
    // BB.5: a graft assignment is immediate like every other task-linked
    // send (crates/atm-core/src/send/mod.rs:381).
    assert_eq!(
        prepared.outbound_request().nudge_mode,
        NudgeMode::Immediate,
        "graft assignments are written immediately"
    );
    // BB.5: the graft branch of the built-in dispatch builder renders the
    // immediate dispatch at write time (crates/atm-core/src/send/hook.rs:51).
    let dispatches = prepared
        .build_received_hook_dispatches(&runtime)
        .expect("build graft assignment dispatch");
    assert_eq!(dispatches.len(), 1, "one line per assignment");
    assert!(matches!(
        dispatches[0].target,
        PostSendBuiltInTarget::Graft(_)
    ));
    // BB.5: an immediate dispatch carries the steer kind
    // (crates/atm-core/src/send/hook.rs:131).
    assert_eq!(dispatches[0].kind, NudgeKind::Steer);
    assert_eq!(
        dispatches[0].event.task_id,
        Some("task-ax1".parse().expect("task id"))
    );
    // BB.5: the position is attached from the durable admission result
    // (crates/atm-core/src/delivery_plan.rs:87). This fixture's async store
    // (`InMemoryAsyncStore`) returns a passive outcome and commits no task
    // row, so only the synchronous path lands an assignment row a position
    // can come from; the async path proves the write mode and dispatch kind.
    if async_path {
        assert_eq!(
            dispatches[0].event.task_transition, None,
            "this fixture's async store commits no assignment row to take a position from"
        );
    } else {
        // BB.5: every assignment carries its landed queue position
        // (crates/atm-core/src/delivery_plan.rs:88).
        assert_eq!(
            dispatches[0].event.task_transition,
            Some(atm_core::boundary::TaskTransition::Queued { position: 1 }),
        );
        // BB.5: a `Queued` transition selects the task_queued template
        // (crates/atm-core/src/boundary/mod.rs:163).
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(
                &dispatches[0].event,
                dispatches[0].kind,
            ),
            atm_core::boundary::BuiltInNudgeTemplateKind::TaskQueued,
        );
    }
    prepared
        .finish(&runtime, &NullObservability)
        .expect("finish graft assignment write");
    // BB.5: an assignment never reaches the pending-marker seam
    // (crates/atm-core/src/write/pipeline.rs:138).
    prepared
        .mark_pending_if_deferred(&runtime)
        .expect("marker seam is a no-op for a graft assignment");
}

#[test]
fn sync_and_async_graft_task_writes_dispatch_task_queued_immediately() {
    assert_graft_assignment_dispatch(false);
    assert_graft_assignment_dispatch(true);
}

#[test]
fn acknowledge_default_template_matches_recorded_pre_ax1_fixture() {
    assert_eq!(
        atm_core::send::default_template(atm_core::boundary::BuiltInNudgeTemplateKind::Acknowledge),
        "<atm kind=\"ack\" from=\"{{from}}\" message-id=\"{{message_id}}\"/>"
    );
}
