//! hx-8jb regression: a lifecycle `task start` notification authored by the
//! ASSIGNEE must attribute `agent=` to the acting member, never to the task
//! head's assigner.
//!
//! Before `27a7d11ca` the `TaskStarted`/`TaskComplete` templates rendered
//! `agent` from the RECIPIENT (the assigner, because these notices are
//! delivered to whoever assigned the task), so every envelope said the
//! assigner had started the work the assignee actually performed. The bug
//! stayed observable in production long after the source fix because the
//! deployed daemon predated the fix — this test pins the behavior THROUGH
//! THE DISPATCH LOOP (write request → `prepare_write_with_runtime` →
//! `build_received_hook_dispatches` → rendered nudge), not just at the
//! template-binding unit level, so a regression in either the event
//! construction or the binding fails here.

use atm_core::boundary::{
    LocalSteerTarget, PostSendBuiltInTarget, RosterEntry, RosterHarness, RosterMemberKind,
};
use atm_core::observability::NullObservability;
use atm_core::send::{SendMessageSource, WriteRequest};
use atm_core::types::{AgentName, ModelName, PaneId, TaskId, TeamName};
use atm_storage::testing::DummyPendingNudgeStore;

#[derive(Default)]
struct InMemoryAsyncStore;

impl atm_storage::contract::sealed::Sealed for InMemoryAsyncStore {}

impl atm_storage::MessageStore for InMemoryAsyncStore {
    fn save_message(
        &self,
        _message: &atm_storage::Message,
    ) -> Result<(), atm_core::error::AtmError> {
        Ok(())
    }
    fn admit_message_with_provenance(
        &self,
        _message: &atm_storage::Message,
        _provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<
        atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>,
        atm_core::error::AtmError,
    > {
        Ok(atm_storage::CommittedTaskWrite {
            operation: Ok(atm_storage::MessageAdmissionOutcome::passive(None)),
            task_events: Vec::new(),
        })
    }
    fn save_messages_atomically(
        &self,
        _messages: &[atm_storage::Message],
    ) -> Result<(), atm_core::error::AtmError> {
        Ok(())
    }
    fn load_message(
        &self,
        _key: &atm_storage::MessageKey,
    ) -> Result<Option<atm_storage::Message>, atm_core::error::AtmError> {
        Ok(None)
    }
    fn list_messages(
        &self,
        _query: &atm_storage::MessageQuery,
    ) -> Result<Vec<atm_storage::Message>, atm_core::error::AtmError> {
        Ok(Vec::new())
    }
    fn delete_message(
        &self,
        _key: &atm_storage::MessageKey,
    ) -> Result<(), atm_core::error::AtmError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl atm_storage::AsyncMessageStore for InMemoryAsyncStore {
    async fn admit_message_with_provenance_async(
        &self,
        message: atm_storage::Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<
        atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>,
        atm_core::error::AtmError,
    > {
        atm_storage::MessageStore::admit_message_with_provenance(self, &message, provenance)
    }
}

fn roster_member(team: &TeamName, agent: &str, pane_id: Option<PaneId>) -> RosterEntry {
    RosterEntry {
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

fn setup() -> (tempfile::TempDir, atm_core::LocalServiceRuntime, TeamName) {
    let root = tempfile::tempdir().expect("temp root");
    let assembly = atm_runtime_test_support::open_isolated_sqlite_boundary(root.path())
        .expect("sqlite runtime");
    let runtime = assembly
        .service_runtime
        .with_async_message_store(std::sync::Arc::new(InMemoryAsyncStore))
        .with_pending_nudge_store(std::sync::Arc::new(DummyPendingNudgeStore::default()));
    let team: TeamName = "test-team".parse().expect("team");
    runtime
        .shared_roster_store_arc()
        .save_roster(&atm_storage::RosterSnapshot {
            team_name: team.clone(),
            members: vec![
                roster_member(&team, "worker", None),
                roster_member(&team, "lead", Some(PaneId::from_cli("%9").expect("pane"))),
            ],
            refreshed_at: None,
        })
        .expect("seed roster");
    (root, runtime, team)
}

/// Fire an assignee-authored `TaskOp::Start` through the real write/dispatch
/// loop and assert the rendered lifecycle nudge attributes the acting member.
#[test]
fn assignee_start_through_dispatch_loop_attributes_actor_not_assigner() {
    let (root, runtime, team) = setup();
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home dir");

    // Step 1: the assigner (lead) creates an open task assigned to worker.
    // A lifecycle `Start` is only valid against an existing assigned row.
    let assign = WriteRequest::new(
        home_dir.clone(),
        home_dir.clone(),
        "lead".parse::<AgentName>().expect("assigner"),
        &format!("worker@{team}"),
        team.clone(),
        SendMessageSource::Inline("assigned work".to_owned()),
        None,
        true,
        Some("HX.1".parse::<TaskId>().expect("task id")),
        false,
    )
    .expect("assignment request");
    let mut prepared =
        atm_core::send::prepare_write_with_runtime(assign, &NullObservability, &runtime)
            .expect("prepare assignment");
    prepared
        .finish(&runtime, &NullObservability)
        .expect("finish assignment (creates open task row)");

    // Step 2: the assignee (worker) performs the transition; lifecycle notices
    // are delivered TO the assigner (lead). From the lead's point of view the
    // notification's recipient is itself — exactly the pre-fix condition that
    // made `agent` render as the assigner.
    let mut request = WriteRequest::new(
        home_dir.clone(),
        home_dir,
        "worker".parse::<AgentName>().expect("actor"),
        &format!("lead@{team}"),
        team.clone(),
        SendMessageSource::Inline("starting the assigned work".to_owned()),
        None,
        false,
        Some("HX.1".parse::<TaskId>().expect("task id")),
        false,
    )
    .expect("write request");
    request.task_op = Some(atm_storage::TaskOp::Start);

    let prepared =
        atm_core::send::prepare_write_with_runtime(request, &NullObservability, &runtime)
            .expect("prepare start write");
    let dispatches = prepared
        .build_received_hook_dispatches(&runtime)
        .expect("dispatches");
    let [dispatch] = dispatches.as_slice() else {
        panic!(
            "expected exactly one lifecycle dispatch, got {}",
            dispatches.len()
        );
    };
    let rendered = match &dispatch.target {
        PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Tmux(target)) => {
            target.rendered_nudge.clone()
        }
        other => panic!("expected tmux steer target, got {other:?}"),
    };

    assert!(
        rendered.contains("agent=\"worker\""),
        "lifecycle nudge must attribute the acting member; rendered: {rendered}"
    );
    assert!(
        !rendered.contains("agent=\"lead\""),
        "lifecycle nudge must NOT attribute the assigner as the acting agent; rendered: {rendered}"
    );
}
