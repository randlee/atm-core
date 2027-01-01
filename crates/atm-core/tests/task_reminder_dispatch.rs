use atm_core::boundary::{
    BuiltInNudgeTemplateKind, MemberKey, RosterEntry, RosterHarness, RosterMemberKind,
    built_in_nudge_template_kind_from_post_send_event,
};
use atm_core::nudge_dispatch::build_task_reminder_dispatch;
use atm_core::schema::AtmMessageId;
use atm_core::types::{AgentName, IsoTimestamp, ModelName, TaskId, TeamName};
use atm_storage::{RosterSnapshot, TaskRow, TaskState};

fn task_row(team: &TeamName) -> TaskRow {
    TaskRow {
        position: None,
        team: team.clone(),
        task_id: "AX5-DISPATCH".parse::<TaskId>().expect("task id"),
        assignee: "recipient".parse::<AgentName>().expect("assignee"),
        assigner: "sender".parse::<AgentName>().expect("assigner"),
        state: TaskState::Assigned,
        assignment_message_id: AtmMessageId::new(),
        description: "remind the recipient from the durable task row".to_owned(),
        assigned_at: IsoTimestamp::now(),
        updated_at: IsoTimestamp::now(),
        last_reminded_at: None,
        reminder_count: 0,
        lead_notified_count: 0,
    }
}

fn member(team: &TeamName, backend: &str) -> RosterEntry {
    let mut metadata_json = atm_core::delivery_channel::test_backend_type_metadata(backend);
    if backend == "herdr" {
        metadata_json.insert("herdrSession".to_owned(), serde_json::json!("ax5-test"));
    }
    RosterEntry {
        harness_session: None,
        team_name: team.clone(),
        agent_name: "recipient".parse().expect("agent"),
        member_kind: RosterMemberKind::Permanent,
        harness: RosterHarness::CodexCli,
        agent_type: atm_core::schema::AgentType::default(),
        model: ModelName::default(),
        recipient_pane_id: None,
        metadata_json,
    }
}

#[test]
fn reminder_dispatch_renders_from_a_task_row_without_assignment_mail() {
    let root = tempfile::tempdir().expect("temporary runtime root");
    let assembly =
        atm_runtime_test_support::open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "ax5-dispatch".parse().expect("team");
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: vec![member(&team, "herdr")],
            refreshed_at: None,
        })
        .expect("roster");
    let row = task_row(&team);
    let key = MemberKey::new(team, row.assignee.clone());

    let dispatch = build_task_reminder_dispatch(
        &assembly.service_runtime,
        &key,
        &row,
        std::slice::from_ref(&row.task_id),
    )
    .expect("missing assignment mail is tolerated")
    .expect("Herdr dispatch");
    assert!(dispatch.event.sender_host.is_none());
    assert_eq!(dispatch.event.task_id, Some(row.task_id));
    assert_eq!(
        dispatch.event.task_transition,
        Some(atm_core::boundary::TaskTransition::Ready)
    );
    assert_eq!(
        built_in_nudge_template_kind_from_post_send_event(&dispatch.event, dispatch.kind),
        BuiltInNudgeTemplateKind::TaskReady
    );
    // BB.5: the task pass is the only source of a ready/reminder prompt and it
    // never asks for an acknowledgement — `build_task_reminder_dispatch` sets
    // `requires_ack: false` (crates/atm-core/src/nudge_dispatch.rs:195).
    assert!(!dispatch.event.requires_ack);
    assert!(!dispatch.event.is_ack);
}

#[test]
fn reminder_dispatch_uses_durable_reminder_count() {
    let root = tempfile::tempdir().expect("temporary runtime root");
    let assembly =
        atm_runtime_test_support::open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "ax5-dispatch".parse().expect("team");
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: vec![member(&team, "herdr")],
            refreshed_at: None,
        })
        .expect("roster");
    let mut row = task_row(&team);
    row.reminder_count = 3;
    let key = MemberKey::new(team, row.assignee.clone());

    let dispatch = build_task_reminder_dispatch(
        &assembly.service_runtime,
        &key,
        &row,
        std::slice::from_ref(&row.task_id),
    )
    .expect("build reminder")
    .expect("Herdr dispatch");
    assert_eq!(
        dispatch.event.task_transition,
        Some(atm_core::boundary::TaskTransition::Reminder { attempt: 3 })
    );
    assert_eq!(
        built_in_nudge_template_kind_from_post_send_event(&dispatch.event, dispatch.kind),
        BuiltInNudgeTemplateKind::TaskReminder
    );
}

#[test]
fn reminder_dispatch_uses_the_configured_non_herdr_assignee_backend() {
    let root = tempfile::tempdir().expect("temporary runtime root");
    let assembly =
        atm_runtime_test_support::open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "ax5-dispatch".parse().expect("team");
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: vec![member(&team, "tmux")],
            refreshed_at: None,
        })
        .expect("roster");
    let row = task_row(&team);
    let key = MemberKey::new(team, row.assignee.clone());

    assert!(
        build_task_reminder_dispatch(
            &assembly.service_runtime,
            &key,
            &row,
            std::slice::from_ref(&row.task_id)
        )
        .expect("recipient lookup")
        .is_some()
    );
}

#[test]
fn reminder_dispatch_propagates_a_broken_task_override() {
    let root = tempfile::tempdir().expect("temporary runtime root");
    let assembly =
        atm_runtime_test_support::open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "ax5-dispatch".parse().expect("team");
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: vec![member(&team, "herdr")],
            refreshed_at: None,
        })
        .expect("roster");
    assembly
        .nudge_template_override_store
        .save_template_override(&team, BuiltInNudgeTemplateKind::TaskReady, "{{ invalid")
        .expect("override");
    let row = task_row(&team);
    let key = MemberKey::new(team, row.assignee.clone());
    assert!(
        build_task_reminder_dispatch(
            &assembly.service_runtime,
            &key,
            &row,
            std::slice::from_ref(&row.task_id)
        )
        .is_err()
    );
}

#[test]
fn reminder_dispatch_names_every_open_task_in_one_body() {
    let root = tempfile::tempdir().expect("temporary runtime root");
    let assembly =
        atm_runtime_test_support::open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "ax5-dispatch".parse().expect("team");
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: vec![member(&team, "herdr")],
            refreshed_at: None,
        })
        .expect("roster");
    let row = task_row(&team);
    let key = MemberKey::new(team, row.assignee.clone());
    let second: TaskId = "AX5-DISPATCH-2".parse().expect("task id");
    let open = [row.task_id.clone(), second.clone()];

    let dispatch = build_task_reminder_dispatch(&assembly.service_runtime, &key, &row, &open)
        .expect("build reminder")
        .expect("Herdr dispatch");
    let body = match &dispatch.target {
        atm_core::boundary::PostSendBuiltInTarget::LocalSteer(
            atm_core::boundary::LocalSteerTarget::Herdr(target),
        ) => target.rendered_nudge.clone(),
        _ => panic!("expected one Herdr nudge"),
    };
    assert!(
        body.contains(&format!("task=\"{}\"", row.task_id)),
        "{body}"
    );
    assert!(
        body.contains(&format!("open=\"{} {second}\"", row.task_id)),
        "one body names both open tasks: {body}"
    );
}
