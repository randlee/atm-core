#![cfg(test)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Map;
use tempfile::tempdir;

use super::{
    ResolvedRecipient, SendExecutionContext, WarningEntry, build_send_delivery_plan,
    persist_message, prepare_send_context, prepare_threaded_message,
};
use crate::boundary::{
    HerdrNudgeTarget, LocalSteerTarget, LocalTmuxNudgeTarget, MailMessageState, MailboxMetadataRow,
    Message, MessageKey, NonClaudeOutboundDeliveryRequest, PostSendBuiltInTarget,
    PostSendHookEvent, RosterEntry, RosterHarness, RosterMemberKind,
};
use crate::config::AtmConfig;
use crate::delivery_execution::{DeliveryExecutionDisposition, execute_delivery_plan};
use crate::delivery_policy::{DeliveryEventFamily, DeliveryHarnessPath, DeliveryRecipientSnapshot};
use crate::observability::{
    AtmLogQuery, AtmLogSnapshot, AtmObservabilityHealth, AtmObservabilityHealthState, CommandEvent,
    LogTailSession, ObservabilityPort,
};
use crate::process::process_is_alive;
use crate::roles::ROLE_TEAM_LEAD;
use crate::schema::{AckIntentFields, AtmMessageId, InboxMessage, ThreadMode};
use crate::send::{SendCommandOutcome, SendMessageSource, SendOutcome, SendRequest};
use crate::service_runtime::RetainedServiceRuntime;
use crate::service_runtime_store::RetainedMailboxRuntime;
use crate::test_support::{EnvGuard, TEST_SENDER, TEST_TEAM};
use crate::types::{AgentName, CommandAction, IsoTimestamp, PaneId, TaskId, TeamName};
use sc_error::Error;

#[test]
fn writer_rejects_task_op_on_foreign_team_or_host_recipient() {
    let temporary = std::env::temp_dir();
    let mut request = SendRequest::new(
        temporary.clone(),
        temporary,
        "sender".parse().unwrap(),
        "recipient@other-team",
        "local-team".parse().unwrap(),
        SendMessageSource::Inline("task".to_owned()),
        None,
        false,
        Some("T1".parse().unwrap()),
        false,
    )
    .unwrap();
    request.task_op = Some(atm_storage::TaskOp::Start);
    let foreign = super::validate_task_request(&mut request).expect_err("foreign team");
    assert!(atm_error::render(&foreign).contains("task commands are local-team only"));

    request.to = Some("recipient@local-team.example.test".parse().unwrap());
    let hosted = super::validate_task_request(&mut request).expect_err("host target");
    assert!(atm_error::render(&hosted).contains("task commands are local-team only"));
}

#[test]
fn legacy_task_complete_request_closes_the_task() {
    let temporary = std::env::temp_dir();
    let producer_1_4_json = serde_json::json!({
        "home_dir": temporary,
        "current_dir": std::env::temp_dir(),
        "caller_identity": "sender",
        "caller_team": "local-team",
        "to": {"agent": "recipient"},
        "message_source": {"Inline": "task"},
        "summary_override": null,
        "requires_ack": false,
        "task_complete": "T1",
        "dry_run": false
    });
    let mut request_1_4: SendRequest =
        serde_json::from_value(producer_1_4_json).expect("1.4.0 request");
    super::validate_task_request(&mut request_1_4).expect("legacy close normalizes");
    assert_eq!(request_1_4.task_id.as_ref().map(TaskId::as_str), Some("T1"));
    assert_eq!(
        request_1_4.task_op,
        Some(atm_storage::TaskOp::Close {
            outcome: atm_storage::TaskCloseOutcome::Completed,
            reason: None,
        })
    );
    assert_eq!(request_1_4.task_complete, None);

    let mut mismatch = request_1_4.clone();
    mismatch.task_op = None;
    mismatch.task_id = Some("T1".parse().expect("task id"));
    mismatch.task_complete = Some("T2".parse().expect("task id"));
    let error = super::validate_task_request(&mut mismatch).expect_err("mismatch rejected");
    assert!(atm_error::render(&error).contains("name different tasks"));
    assert!(atm_error::render(&error).contains("Recovery:"));

    let mut explicit = mismatch;
    explicit.task_op = Some(atm_storage::TaskOp::Start);
    super::validate_task_request(&mut explicit).expect("typed operation wins");
    assert_eq!(explicit.task_id.as_ref().map(TaskId::as_str), Some("T1"));
    assert_eq!(explicit.task_op, Some(atm_storage::TaskOp::Start));
    assert_eq!(explicit.task_complete, None);
}

pub(crate) fn message(
    from: &str,
    message_id: AtmMessageId,
    parent_message_id: Option<AtmMessageId>,
    thread_mode: Option<ThreadMode>,
) -> InboxMessage {
    let ack_intent = AckIntentFields::not_required();
    InboxMessage {
        from: from.parse::<AgentName>().expect("agent"),
        source_chat_id: None,
        text: "hello".to_string(),
        timestamp: IsoTimestamp::now(),
        read: false,
        source_team: Some(TEST_TEAM.parse::<TeamName>().expect("team")),
        destination_chat_id: None,
        summary: None,
        message_id: Some(message_id),
        requires_ack: ack_intent.requires_ack,
        pending_ack_at: ack_intent.pending_ack_at,
        acknowledged_at: ack_intent.acknowledged_at,
        acknowledges_message_id: None,
        parent_message_id,
        thread_mode,
        expires_at: None,
        task_id: None,
        placement: None,
        task_op: None,
        task_complete: None,
        extra: Map::new(),
    }
}

pub(super) fn install_home_env(home_dir: &Path) -> EnvGuard {
    EnvGuard::set_many([
        ("HOME", Some(home_dir.to_str().expect("utf8 home"))),
        ("USERPROFILE", None),
        ("ATM_LOG_DIR", None),
    ])
}

#[test]
fn warning_render_keeps_catalog_recovery_singleton() {
    let error = atm_error::from_code_with_defaults(
        atm_error::ATM_CONFIG_PARSE_FAILED,
        "post-send hook configuration is invalid",
    );
    let warning = WarningEntry::with_code(
        error.code(),
        format!(
            "warning: post-send hook config lookup failed: {}.",
            atm_error::render(&error)
        ),
        Some(atm_error::render(&error)),
    );

    assert_eq!(warning.render().matches("Recovery:").count(), 1);
}

pub(crate) struct TestRuntime {
    commit_error_message: Option<&'static str>,
    recipient_harness: DeliveryHarnessPath,
    claude_roster_members: Vec<AgentName>,
    team_roster_override: Option<Vec<RosterEntry>>,
    pub(crate) roster_member_missing: bool,
    pub(super) appended_messages: Mutex<Vec<InboxMessage>>,
    pub(super) non_claude_deliveries: Mutex<Vec<NonClaudeOutboundDeliveryRequest>>,
    pub(crate) persisted_records: Mutex<Vec<Message>>,
    pub(super) mailbox_rows: Mutex<Vec<MailboxMetadataRow>>,
    pub(super) mailbox_metadata_queries: AtomicUsize,
    pub(super) persisted_states: Mutex<Vec<MailMessageState>>,
}

impl TestRuntime {
    pub(crate) fn new(
        commit_error_message: Option<&'static str>,
        recipient_harness: DeliveryHarnessPath,
    ) -> Self {
        Self {
            commit_error_message,
            recipient_harness,
            claude_roster_members: vec![AgentName::from_validated("recipient")],
            team_roster_override: None,
            roster_member_missing: false,
            appended_messages: Mutex::new(Vec::new()),
            non_claude_deliveries: Mutex::new(Vec::new()),
            persisted_records: Mutex::new(Vec::new()),
            mailbox_rows: Mutex::new(Vec::new()),
            mailbox_metadata_queries: AtomicUsize::new(0),
            persisted_states: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn with_team_roster(mut self, roster: Vec<RosterEntry>) -> Self {
        self.team_roster_override = Some(roster);
        self
    }
}

impl crate::boundary::sealed::Sealed for TestRuntime {}
impl RetainedServiceRuntime for TestRuntime {
    fn load_config(&self, _current_dir: &Path) -> Result<Option<AtmConfig>, Error> {
        Ok(None)
    }

    fn inbox_path(
        &self,
        home_dir: &Path,
        _team: &TeamName,
        _agent: &AgentName,
    ) -> Result<PathBuf, Error> {
        Ok(home_dir.join("inbox.jsonl"))
    }

    fn load_seen_watermark(
        &self,
        _home_dir: &Path,
        _team: &TeamName,
        _agent: &AgentName,
    ) -> Result<Option<IsoTimestamp>, Error> {
        Ok(None)
    }

    fn save_seen_watermark(
        &self,
        _home_dir: &Path,
        _team: &TeamName,
        _agent: &AgentName,
        _timestamp: IsoTimestamp,
    ) -> Result<(), Error> {
        Ok(())
    }

    fn deliver_non_claude_payloads(
        &self,
        recipient: &DeliveryRecipientSnapshot,
        messages: &[InboxMessage],
    ) -> Result<(), Error> {
        self.non_claude_deliveries
            .lock()
            .expect("non-claude deliveries lock")
            .push(NonClaudeOutboundDeliveryRequest {
                team: recipient.team.clone(),
                agent: recipient.agent.clone(),
                recipient_pane_id: recipient.recipient_pane_id.clone(),
                messages: messages.to_vec(),
            });
        Ok(())
    }

    fn load_roster_member(&self, team: &TeamName, agent: &AgentName) -> Option<RosterEntry> {
        if self.roster_member_missing {
            return None;
        }
        if let Some(roster) = &self.team_roster_override {
            return roster
                .iter()
                .find(|entry| entry.team_name == *team && entry.agent_name == *agent)
                .cloned();
        }
        Some(RosterEntry {
            harness_session: None,
            team_name: team.clone(),
            agent_name: agent.clone(),
            member_kind: RosterMemberKind::Permanent,
            harness: match self.recipient_harness {
                DeliveryHarnessPath::ClaudeCode => RosterHarness::ClaudeCode,
                DeliveryHarnessPath::NonClaude => RosterHarness::CodexCli,
            },
            agent_type: crate::schema::AgentType::default(),
            model: crate::types::ModelName::default(),
            recipient_pane_id: None,
            metadata_json: Map::new(),
        })
    }

    fn load_team_roster(&self, team: &TeamName) -> Vec<RosterEntry> {
        if self.roster_member_missing {
            return Vec::new();
        }
        if let Some(roster) = &self.team_roster_override {
            return roster
                .iter()
                .filter(|entry| entry.team_name == *team)
                .cloned()
                .collect();
        }
        vec![roster_entry(
            AgentName::from_validated("recipient"),
            self.recipient_harness,
        )]
    }

    fn list_roster_teams(&self) -> Vec<TeamName> {
        self.team_roster_override
            .as_ref()
            .map(|roster| {
                roster
                    .iter()
                    .map(|entry| entry.team_name.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_else(|| vec![TeamName::from_validated(TEST_TEAM)])
    }
}

fn roster_entry(agent_name: AgentName, harness: DeliveryHarnessPath) -> RosterEntry {
    RosterEntry {
        harness_session: None,
        team_name: TeamName::from_validated(TEST_TEAM),
        agent_name,
        member_kind: RosterMemberKind::Permanent,
        harness: match harness {
            DeliveryHarnessPath::ClaudeCode => RosterHarness::ClaudeCode,
            DeliveryHarnessPath::NonClaude => RosterHarness::CodexCli,
        },
        agent_type: crate::schema::AgentType::default(),
        model: crate::types::ModelName::default(),
        recipient_pane_id: None,
        metadata_json: Map::new(),
    }
}

impl RetainedMailboxRuntime for TestRuntime {
    fn acknowledge_message_atomically(
        &self,
        source: &atm_storage::contract::AcknowledgementSource,
        builder: Arc<dyn atm_storage::contract::AcknowledgementReplyBuilder>,
    ) -> Result<atm_storage::contract::AcknowledgementCommit, Error> {
        let mut records = self
            .persisted_records
            .lock()
            .expect("persisted records lock");
        let source_index = records
            .iter()
            .position(|record| {
                record.team == source.team
                    && record.agent == source.agent
                    && record.envelope.message_id == Some(source.message_id)
            })
            .ok_or_else(|| {
                atm_error::atm_message_validation_failed_default(
                    "acknowledgement source was not found",
                )
            })?;
        let mut acknowledged_source = records[source_index].clone();
        if acknowledged_source.envelope.pending_ack_at.is_none()
            || acknowledged_source.envelope.acknowledged_at.is_some()
        {
            return Err(atm_error::atm_message_validation_failed_default(
                "acknowledgement source is not pending acknowledgement",
            ));
        }
        if records.iter().any(|record| {
            record.team == source.team
                && record.agent == source.agent
                && record.envelope.parent_message_id == Some(source.message_id)
        }) {
            return Err(atm_error::atm_message_validation_failed_default(
                "acknowledgement source already has a successor",
            ));
        }

        let reply = builder.build_reply(&acknowledged_source)?;
        acknowledged_source.envelope.read = true;
        acknowledged_source.envelope.pending_ack_at = None;
        acknowledged_source.envelope.acknowledged_at = Some(IsoTimestamp::now());
        records[source_index] = acknowledged_source.clone();
        if let Some(reply_index) = records
            .iter()
            .position(|record| record.message_key == reply.message_key)
        {
            records[reply_index] = reply.clone();
        } else {
            records.push(reply.clone());
        }
        Ok(atm_storage::contract::AcknowledgementCommit {
            reply,
            source: acknowledged_source,
        })
    }

    fn admit_message_record_with_outcome(
        &self,
        home_dir: &Path,
        record: Message,
        _provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, Error> {
        let existing =
            self.load_message_record(home_dir, &record.team, &record.agent, &record.message_key)?;
        if existing.is_none() {
            self.persist_message_record(record)?;
        }
        Ok(atm_storage::CommittedTaskWrite {
            operation: Ok(atm_storage::MessageAdmissionOutcome::passive(existing)),
            task_events: Vec::new(),
        })
    }

    fn query_mailbox_metadata_rows(
        &self,
        _home_dir: &Path,
        _team: &TeamName,
        _agent: &AgentName,
        _limit: Option<usize>,
    ) -> Result<Vec<MailboxMetadataRow>, Error> {
        self.mailbox_metadata_queries
            .fetch_add(1, Ordering::Relaxed);
        Ok(self.mailbox_rows.lock().expect("mailbox rows lock").clone())
    }

    fn load_message_record(
        &self,
        _home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
        message_key: &MessageKey,
    ) -> Result<Option<Message>, Error> {
        Ok(self
            .persisted_records
            .lock()
            .expect("persisted records lock")
            .iter()
            .find(|record| {
                &record.team == team && &record.agent == agent && &record.message_key == message_key
            })
            .cloned())
    }

    fn persist_message_record(&self, record: Message) -> Result<(), Error> {
        if let Some(message) = self.commit_error_message {
            return Err(atm_error::atm_mailbox_write_failed(message));
        }
        self.persisted_records
            .lock()
            .expect("persisted records lock")
            .push(record);
        Ok(())
    }

    fn persist_message_state(&self, state: MailMessageState) -> Result<(), Error> {
        self.persisted_states
            .lock()
            .expect("persisted states lock")
            .push(state);
        Ok(())
    }
}

#[test]
fn write_ingress_carries_canonical_roster_members_forward() {
    let root = tempdir().expect("root");
    let team = TeamName::from_validated(TEST_TEAM);
    let roster = [("sender", "sender-alias"), ("recipient", "recipient-alias")]
        .into_iter()
        .map(|(name, alias)| {
            let mut metadata_json = Map::new();
            metadata_json.insert(
                "alias".to_owned(),
                serde_json::Value::String(alias.to_owned()),
            );
            RosterEntry {
                harness_session: None,
                team_name: team.clone(),
                agent_name: AgentName::from_validated(name),
                member_kind: RosterMemberKind::Permanent,
                harness: RosterHarness::ClaudeCode,
                agent_type: crate::schema::AgentType::Worker,
                model: crate::types::ModelName::default(),
                recipient_pane_id: None,
                metadata_json,
            }
        })
        .collect();
    let runtime = TestRuntime {
        team_roster_override: Some(roster),
        ..TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode)
    };
    let mut request = send_request(root.path());
    request.caller_identity = AgentName::from_validated("sender-alias");
    request.to = Some("recipient-alias".parse().expect("alias target"));

    let context = prepare_send_context(&runtime, &mut request).expect("admitted context");

    assert_eq!(request.caller_identity.as_str(), "sender");
    assert_eq!(context.canonical_sender.as_str(), "sender");
    assert_eq!(context.recipient.agent.as_str(), "recipient");
}

#[test]
fn ordinary_caller_in_team_tool_is_admitted_as_an_ordinary_sender() {
    let root = tempdir().expect("root");
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode);
    let mut request = send_request(root.path());
    request.caller_identity = AgentName::from_validated("atm-bd");
    request.caller_team = TeamName::from_validated("tool");

    let context = prepare_send_context(&runtime, &mut request)
        .expect("ADR-066 D4: an ordinary tool-team caller sends like any other caller");

    assert_eq!(context.canonical_sender.as_str(), "atm-bd");
    assert_eq!(context.canonical_sender_team.as_str(), "tool");
}

#[test]
fn ordinary_caller_cannot_take_the_daemon_owned_cron_tool_principal() {
    let root = tempdir().expect("root");
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode);
    let mut request = send_request(root.path());
    request.caller_identity = AgentName::from_validated("cron");
    request.caller_team = TeamName::from_validated("tool");

    assert!(prepare_send_context(&runtime, &mut request).is_err());
}

#[test]
fn unique_name_d03_default_retained_runtime_resolves_bare_alias_to_remote_owner() {
    let root = tempdir().expect("root");
    let local_team = TeamName::from_validated(TEST_TEAM);
    let remote_team = TeamName::from_validated("remote-team");
    let mut alias_metadata = Map::new();
    alias_metadata.insert(
        "alias".to_owned(),
        serde_json::Value::String("remote-alias".to_owned()),
    );
    let runtime = TestRuntime {
        team_roster_override: Some(vec![
            RosterEntry {
                harness_session: None,
                team_name: local_team.clone(),
                agent_name: AgentName::from_validated("sender"),
                member_kind: RosterMemberKind::Permanent,
                harness: RosterHarness::ClaudeCode,
                agent_type: crate::schema::AgentType::Worker,
                model: crate::types::ModelName::default(),
                recipient_pane_id: None,
                metadata_json: Map::new(),
            },
            RosterEntry {
                harness_session: None,
                team_name: remote_team.clone(),
                agent_name: AgentName::from_validated("recipient"),
                member_kind: RosterMemberKind::Permanent,
                harness: RosterHarness::ClaudeCode,
                agent_type: crate::schema::AgentType::Worker,
                model: crate::types::ModelName::default(),
                recipient_pane_id: None,
                metadata_json: alias_metadata,
            },
        ]),
        ..TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode)
    };
    let mut request = send_request(root.path());
    request.caller_identity = AgentName::from_validated("sender");
    request.caller_team = local_team;
    request.to = Some("remote-alias".parse().expect("bare alias target"));

    let context = prepare_send_context(&runtime, &mut request).expect("admitted context");

    assert_eq!(context.recipient.team, remote_team);
    assert_eq!(context.recipient.agent.as_str(), "recipient");
}

#[test]
fn unique_name_d13_host_qualified_alias_keeps_wire_token_and_resolves_on_ingress() {
    let root = tempdir().expect("root");
    let local_team = TeamName::from_validated(TEST_TEAM);
    let remote_team = TeamName::from_validated("remote-team");
    let mut alias_metadata = Map::new();
    alias_metadata.insert(
        "alias".to_owned(),
        serde_json::Value::String("remote-alias".to_owned()),
    );
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode).with_team_roster(vec![
        RosterEntry {
            harness_session: None,
            team_name: local_team.clone(),
            agent_name: AgentName::from_validated("sender"),
            member_kind: RosterMemberKind::Permanent,
            harness: RosterHarness::ClaudeCode,
            agent_type: crate::schema::AgentType::Worker,
            model: crate::types::ModelName::default(),
            recipient_pane_id: None,
            metadata_json: Map::new(),
        },
        RosterEntry {
            harness_session: None,
            team_name: remote_team.clone(),
            agent_name: AgentName::from_validated("recipient"),
            member_kind: RosterMemberKind::Permanent,
            harness: RosterHarness::ClaudeCode,
            agent_type: crate::schema::AgentType::Worker,
            model: crate::types::ModelName::default(),
            recipient_pane_id: None,
            metadata_json: alias_metadata,
        },
    ]);
    let mut request = send_request(root.path());
    request.caller_identity = AgentName::from_validated("sender");
    request.caller_team = local_team;
    request.to = Some(
        "remote-alias@remote-team.remote.example.test"
            .parse()
            .expect("host-qualified alias target"),
    );

    let context = prepare_send_context(&runtime, &mut request).expect("admitted context");

    assert_eq!(context.recipient.team, remote_team);
    assert_eq!(context.recipient.agent.as_str(), "recipient");
    let forwarded = request.to.expect("wire target remains present");
    assert_eq!(forwarded.agent().as_str(), "remote-alias");
    assert_eq!(forwarded.team().map(TeamName::as_str), Some("remote-team"));
    assert_eq!(
        forwarded.host().map(|host| host.as_str()),
        Some("remote.example.test")
    );
}

#[test]
fn unique_name_d12_self_send_via_alias_is_rejected_after_ingress_resolution() {
    let root = tempdir().expect("root");
    let team = TeamName::from_validated(TEST_TEAM);
    let mut metadata_json = Map::new();
    metadata_json.insert(
        "alias".to_owned(),
        serde_json::Value::String("sender-alias".to_owned()),
    );
    let runtime = TestRuntime {
        team_roster_override: Some(vec![RosterEntry {
            harness_session: None,
            team_name: team.clone(),
            agent_name: AgentName::from_validated("sender"),
            member_kind: RosterMemberKind::Permanent,
            harness: RosterHarness::ClaudeCode,
            agent_type: crate::schema::AgentType::Worker,
            model: crate::types::ModelName::default(),
            recipient_pane_id: None,
            metadata_json,
        }]),
        ..TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode)
    };
    let mut request = send_request(root.path());
    request.caller_identity = AgentName::from_validated("sender");
    request.to = Some("sender-alias".parse().expect("alias target"));

    let error = match prepare_send_context(&runtime, &mut request) {
        Ok(_) => panic!("canonicalized self-address must be rejected"),
        Err(error) => error,
    };

    assert!(error.is(atm_error::ATM_SELF_ADDRESSED_SEND_INVALID));
}

pub(super) fn delivery_snapshot(harness: DeliveryHarnessPath) -> DeliveryRecipientSnapshot {
    DeliveryRecipientSnapshot {
        agent: AgentName::from_validated("recipient"),
        team: TeamName::from_validated(TEST_TEAM),
        harness,
        recipient_pane_id: None,
        local_tmux_post_send: false,
        local_herdr_post_send: false,
        herdr_agent: None,
        herdr_session: None,
        graft_post_send: false,
        bare_cli_post_send: false,
        roster_backed: true,
        direct: None,
    }
}

#[test]
fn tmux_and_herdr_dispatches_share_the_rendered_template() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let event = PostSendHookEvent {
        sender: AgentName::from_validated(TEST_SENDER),
        sender_chat_id: None,
        sender_team: TeamName::from_validated(TEST_TEAM),
        sender_host: None,
        recipient: AgentName::from_validated("recipient"),
        recipient_team: TeamName::from_validated(TEST_TEAM),
        message_id: "01KZ0000000000000000000000".parse().expect("message"),
        description: "rendered description".to_owned(),
        requires_ack: false,
        is_ack: false,
        task_id: None,
        task_transition: None,
        recipient_pane_id: Some(PaneId::from_cli("%1").expect("pane")),
    };
    let mut tmux_snapshot = delivery_snapshot(DeliveryHarnessPath::NonClaude);
    tmux_snapshot.recipient_pane_id = event.recipient_pane_id.clone();
    tmux_snapshot.local_tmux_post_send = true;
    let tmux = super::hook::build_built_in_dispatch(
        &runtime,
        &tmux_snapshot,
        &event,
        false,
        crate::send::NudgeMode::Immediate,
    )
    .expect("tmux dispatch result")
    .expect("tmux dispatch");
    let mut herdr_snapshot = tmux_snapshot.clone();
    herdr_snapshot.local_tmux_post_send = false;
    herdr_snapshot.local_herdr_post_send = true;
    let herdr = super::hook::build_built_in_dispatch(
        &runtime,
        &herdr_snapshot,
        &event,
        false,
        crate::send::NudgeMode::Immediate,
    )
    .expect("Herdr dispatch result")
    .expect("Herdr dispatch");
    let PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Tmux(LocalTmuxNudgeTarget {
        rendered_nudge: tmux_text,
        ..
    })) = tmux.target
    else {
        panic!("expected tmux target");
    };
    let PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Herdr(HerdrNudgeTarget {
        rendered_nudge: herdr_text,
        ..
    })) = herdr.target
    else {
        panic!("expected Herdr target");
    };
    let mut bare_cli_snapshot = delivery_snapshot(DeliveryHarnessPath::NonClaude);
    bare_cli_snapshot.bare_cli_post_send = true;
    let direct = crate::boundary::DirectSessionTarget::CodexQueue {
        thread: atm_storage::contract::CodexThreadId::parse("12345678-1234-1234-1234-123456789abc")
            .unwrap(),
    };
    bare_cli_snapshot.direct = Some(direct.clone());
    let bare_cli = super::hook::build_built_in_dispatch(
        &runtime,
        &bare_cli_snapshot,
        &event,
        false,
        crate::send::NudgeMode::Immediate,
    )
    .expect("bare-CLI dispatch result")
    .expect("bare-CLI dispatch");
    assert_eq!(bare_cli.direct, Some(direct));
    let chat_bound = super::hook::build_built_in_dispatch(
        &runtime,
        &bare_cli_snapshot,
        &event,
        true,
        crate::send::NudgeMode::Immediate,
    )
    .unwrap()
    .unwrap();
    assert_eq!(chat_bound.direct, None);
    assert_eq!(chat_bound.target, bare_cli.target);
    let PostSendBuiltInTarget::QueuePull(target) = bare_cli.target else {
        panic!("expected bare-CLI queue-pull target");
    };
    assert_eq!(target.body, tmux_text);
    assert!(!target.body.contains("full immutable body"));
    assert_eq!(tmux_text, herdr_text);
}

#[test]
fn post_send_herdr_skips_a_nonconforming_canonical_recipient_without_panicking() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let event = PostSendHookEvent {
        sender: AgentName::from_validated(TEST_SENDER),
        sender_chat_id: None,
        sender_team: TeamName::from_validated(TEST_TEAM),
        sender_host: None,
        recipient: AgentName::from_validated("TeamLead"),
        recipient_team: TeamName::from_validated(TEST_TEAM),
        message_id: "01KZ0000000000000000000000".parse().expect("message"),
        description: "invalid herdr canonical name".to_owned(),
        requires_ack: false,
        is_ack: false,
        task_id: None,
        task_transition: None,
        recipient_pane_id: None,
    };
    let mut snapshot = delivery_snapshot(DeliveryHarnessPath::NonClaude);
    snapshot.local_herdr_post_send = true;

    let dispatch = super::hook::build_built_in_dispatch(
        &runtime,
        &snapshot,
        &event,
        false,
        crate::send::NudgeMode::Immediate,
    )
    .expect("invalid fallback is advisory, not an error");

    assert!(dispatch.is_none(), "invalid Herdr fallback must be skipped");
}

pub(super) fn outbound_message() -> InboxMessage {
    let ack_intent = AckIntentFields::not_required();
    InboxMessage {
        from: AgentName::from_validated(TEST_SENDER),
        source_chat_id: None,
        text: "hello".to_string(),
        timestamp: IsoTimestamp::now(),
        read: false,
        source_team: Some(TeamName::from_validated(TEST_TEAM)),
        destination_chat_id: None,
        summary: Some("hello".to_string()),
        message_id: Some(AtmMessageId::new()),
        requires_ack: ack_intent.requires_ack,
        pending_ack_at: ack_intent.pending_ack_at,
        acknowledged_at: ack_intent.acknowledged_at,
        acknowledges_message_id: None,
        parent_message_id: None,
        thread_mode: None,
        expires_at: None,
        task_id: Some("task-123".parse().expect("task id")),
        placement: None,
        task_op: None,
        task_complete: None,
        extra: Map::new(),
    }
}
pub(super) fn send_request(home_dir: &Path) -> SendRequest {
    SendRequest::new(
        home_dir.to_path_buf(),
        home_dir.to_path_buf(),
        AgentName::from_validated(TEST_SENDER),
        &format!("recipient@{TEST_TEAM}"),
        TeamName::from_validated(TEST_TEAM),
        SendMessageSource::Inline("hello".to_string()),
        Some("hello".to_string()),
        false,
        None,
        false,
    )
    .expect("test send request")
}

fn self_addressed_send_request(home_dir: &Path) -> SendRequest {
    let mut request = send_request(home_dir);
    request.to = Some(
        format!("{TEST_SENDER}@{TEST_TEAM}")
            .parse()
            .expect("self address"),
    );
    request
}

fn send_runtime_with_missing_claude_member() -> TestRuntime {
    let mut runtime = TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode);
    runtime.claude_roster_members.clear();
    runtime
}

fn send_runtime_with_missing_atm_roster_member() -> TestRuntime {
    let mut runtime = TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode);
    runtime.roster_member_missing = true;
    runtime
}

#[derive(Default)]
pub(super) struct RecordingObservability {
    // Mutex records concurrent delivery-policy events for deterministic assertions.
    events: Mutex<Vec<CommandEvent>>,
}

#[test]
fn path_body_detection_emits_structured_warning_event() {
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    let context = SendExecutionContext {
        recipient: ResolvedRecipient {
            agent: AgentName::from_validated("recipient"),
            team: TeamName::from_validated(TEST_TEAM),
        },
        canonical_sender: AgentName::from_validated(TEST_SENDER),
        canonical_sender_team: TeamName::from_validated(TEST_TEAM),
        canonical_sender_chat_id: None,
        inbox_path: tempdir.path().join("recipient.jsonl"),
        delivery_snapshot: delivery_snapshot(DeliveryHarnessPath::NonClaude),
        delivery_family: DeliveryEventFamily::NewMessage,
        warnings: Vec::new(),
    };
    let outcome = SendOutcome {
        action: CommandAction::Send,
        team: TeamName::from_validated(TEST_TEAM),
        agent: AgentName::from_validated("recipient"),
        sender: AgentName::from_validated(TEST_SENDER),
        outcome: SendCommandOutcome::Sent,
        message_id: AtmMessageId::new(),
        requires_ack: false,
        task_id: None,
        task_complete: None,
        already_closed: None,
        summary: Some("path reference".to_owned()),
        message: None,
        warnings: Vec::new(),
        dry_run: false,
    };

    super::emit_path_body_detection_event(&observability, &outcome, None, &context);

    let events = observability.events.lock().expect("events lock");
    assert!(events.iter().any(|event| {
        event.action.as_str() == "path_body_detected"
            && event.outcome.as_str() == "warn"
            && event
                .error_message
                .as_deref()
                .is_some_and(|message| message.contains("content_format=path-ref"))
    }));
}

impl crate::boundary::sealed::Sealed for RecordingObservability {}

impl ObservabilityPort for RecordingObservability {
    fn emit(&self, event: CommandEvent) -> Result<(), Error> {
        self.events.lock().expect("events lock").push(event);
        Ok(())
    }

    fn query(&self, _req: AtmLogQuery) -> Result<AtmLogSnapshot, Error> {
        Ok(AtmLogSnapshot::default())
    }

    fn follow(&self, _req: AtmLogQuery) -> Result<LogTailSession, Error> {
        Ok(LogTailSession::empty())
    }

    fn health(&self) -> Result<AtmObservabilityHealth, Error> {
        Ok(AtmObservabilityHealth {
            active_log_path: None,
            logging_state: AtmObservabilityHealthState::Unavailable,
            query_state: Some(AtmObservabilityHealthState::Unavailable),
            maintenance: None,
            diagnostic: None,
            jsonl: Default::default(),
            timeline: Default::default(),
            degraded: Vec::new(),
            export: None,
            detail: Some("test observer".to_string()),
        })
    }
}

#[test]
fn sqlite_failure_is_an_error_without_a_degraded_delivery() {
    for harness in [
        DeliveryHarnessPath::ClaudeCode,
        DeliveryHarnessPath::NonClaude,
    ] {
        let runtime = TestRuntime::new(Some("sqlite write failed"), harness);
        let tempdir = tempdir().expect("tempdir");
        let inbox_path = tempdir.path().join("recipient.jsonl");

        let error = persist_message(
            &runtime,
            tempdir.path(),
            &delivery_snapshot(harness),
            &inbox_path,
            &outbound_message(),
            false,
            None,
        )
        .expect_err("a failed SQLite write must not become a recovered delivery");

        assert!(error.is(atm_error::ATM_MAILBOX_WRITE_FAILED));
        assert!(
            runtime
                .non_claude_deliveries
                .lock()
                .expect("non-claude deliveries lock")
                .is_empty(),
            "a failed database write must not emit a fallback payload"
        );
        assert!(
            runtime
                .persisted_records
                .lock()
                .expect("persisted records lock")
                .is_empty(),
            "a failed database write must not leave a durable record"
        );
    }
}

#[test]
fn ordinary_persist_skips_the_unneeded_mailbox_projection() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let tempdir = tempdir().expect("tempdir");
    let inbox_path = tempdir.path().join("recipient.jsonl");

    persist_message(
        &runtime,
        tempdir.path(),
        &delivery_snapshot(DeliveryHarnessPath::NonClaude),
        &inbox_path,
        &outbound_message(),
        false,
        None,
    )
    .expect("ordinary message persists");

    assert_eq!(
        runtime.mailbox_metadata_queries.load(Ordering::Relaxed),
        0,
        "a non-threaded immutable message has no mailbox thread state to read"
    );
}

#[test]
fn duplicate_ulid_with_different_immutable_payload_is_rejected_without_overwrite() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let tempdir = tempdir().expect("tempdir");
    let inbox_path = tempdir.path().join("recipient.jsonl");
    let recipient = delivery_snapshot(DeliveryHarnessPath::NonClaude);
    let original = outbound_message();
    persist_message(
        &runtime,
        tempdir.path(),
        &recipient,
        &inbox_path,
        &original,
        false,
        None,
    )
    .expect("original write");

    let mut conflicting = original.clone();
    conflicting.text = "different immutable payload".to_string();
    let error = persist_message(
        &runtime,
        tempdir.path(),
        &recipient,
        &inbox_path,
        &conflicting,
        false,
        None,
    )
    .expect_err("mismatched duplicate ULID must fail");

    assert!(error.is(atm_error::ATM_MESSAGE_ID_CONFLICT));
    let records = runtime
        .persisted_records
        .lock()
        .expect("persisted records lock");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].envelope.text, original.text);
}

#[test]
fn duplicate_ulid_with_same_immutable_payload_is_idempotent() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let tempdir = tempdir().expect("tempdir");
    let inbox_path = tempdir.path().join("recipient.jsonl");
    let recipient = delivery_snapshot(DeliveryHarnessPath::NonClaude);
    let original = outbound_message();

    persist_message(
        &runtime,
        tempdir.path(),
        &recipient,
        &inbox_path,
        &original,
        false,
        None,
    )
    .expect("original write");
    persist_message(
        &runtime,
        tempdir.path(),
        &recipient,
        &inbox_path,
        &original,
        false,
        None,
    )
    .expect("same immutable replay");

    assert_eq!(
        runtime
            .persisted_records
            .lock()
            .expect("persisted records lock")
            .len(),
        1
    );
}

#[test]
#[serial_test::serial(env)]
fn claude_harness_delivery_no_longer_has_append_degradation_path() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode);
    let tempdir = tempdir().expect("tempdir");
    let context = SendExecutionContext {
        recipient: ResolvedRecipient {
            agent: AgentName::from_validated("recipient"),
            team: TeamName::from_validated(TEST_TEAM),
        },
        canonical_sender: AgentName::from_validated(TEST_SENDER),
        canonical_sender_team: TeamName::from_validated(TEST_TEAM),
        canonical_sender_chat_id: None,
        inbox_path: tempdir.path().join("recipient.jsonl"),
        delivery_snapshot: delivery_snapshot(DeliveryHarnessPath::ClaudeCode),
        delivery_family: DeliveryEventFamily::NewMessage,
        warnings: Vec::new(),
    };
    let persistence = crate::send::DeliveryPersistenceResult::persisted(outbound_message());
    let plan = build_send_delivery_plan(&context, false, false, &persistence).expect("plan");
    let execution = execute_delivery_plan(&runtime, None, &plan).expect("direct delivery");

    assert_eq!(
        execution.disposition,
        DeliveryExecutionDisposition::Delivered
    );
    assert!(execution.warnings.is_empty());
}

#[test]
fn rejected_task_report_uses_plain_message_post_write_snapshot() {
    let mut message = outbound_message();
    message.task_id = Some("T1".parse().expect("task id"));
    message.task_op = Some(atm_storage::TaskOp::Close {
        outcome: atm_storage::TaskCloseOutcome::Completed,
        reason: Some("report".to_owned()),
    });
    let persistence = crate::send::DeliveryPersistenceResult::persisted(message)
        .with_task_rejection(Some(atm_error::atm_message_validation_failed_default(
            "task close rejected; report delivered",
        )));

    assert!(persistence.task_rejection.is_some());
    assert_eq!(persistence.original_message.task_id, None);
    assert_eq!(persistence.original_message.task_op, None);
    assert_eq!(persistence.original_message.task_complete, None);
    assert_eq!(persistence.original_message.placement, None);
}

#[test]
fn send_sqlite_failure_is_an_error_without_outbound_delivery_or_hook() {
    let runtime = TestRuntime::new(Some("sqlite write failed"), DeliveryHarnessPath::NonClaude);
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    let error = super::send_mail_with_runtime_impl(
        send_request(tempdir.path()),
        &observability,
        &runtime,
        None,
    )
    .expect_err("failed SQLite admission must fail the send");

    assert!(error.is(atm_error::ATM_MAILBOX_WRITE_FAILED));
    assert!(
        runtime
            .non_claude_deliveries
            .lock()
            .expect("non-claude deliveries lock")
            .is_empty()
    );
    assert!(
        runtime
            .persisted_records
            .lock()
            .expect("persisted records lock")
            .is_empty(),
        "a failed SQLite admission must not leave a persisted record"
    );
}

#[test]
fn send_aliases_are_resolved_before_any_message_is_persisted() {
    let mut runtime = TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode);
    let sender_alias = format!("sender_{TEST_TEAM}");
    let recipient_alias = format!("recipient_{TEST_TEAM}");
    let mut sender = roster_entry(
        AgentName::from_validated("canonical-sender"),
        DeliveryHarnessPath::ClaudeCode,
    );
    sender
        .metadata_json
        .insert("alias".to_string(), serde_json::json!(&sender_alias));
    let mut recipient = roster_entry(
        AgentName::from_validated("canonical-recipient"),
        DeliveryHarnessPath::ClaudeCode,
    );
    recipient
        .metadata_json
        .insert("alias".to_string(), serde_json::json!(&recipient_alias));
    runtime.team_roster_override = Some(vec![sender, recipient]);
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    let mut request = send_request(tempdir.path());
    request.caller_identity = AgentName::from_validated(sender_alias.clone());
    request.to = Some(
        format!("{recipient_alias}@{TEST_TEAM}")
            .parse()
            .expect("alias recipient"),
    );
    request.task_id = Some("task-123".parse().expect("task id"));

    let outcome = super::send_mail_with_runtime_impl(request, &observability, &runtime, None)
        .expect("alias send succeeds");
    assert_eq!(outcome.sender.as_str(), "canonical-sender");
    assert_eq!(outcome.agent.as_str(), "canonical-recipient");
    let records = runtime.persisted_records.lock().expect("records lock");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].agent.as_str(), "canonical-recipient");
    assert_eq!(records[0].envelope.from.as_str(), "canonical-sender");
    assert_eq!(
        records[0].envelope.task_id.as_ref().map(TaskId::as_str),
        Some("task-123")
    );
    let serialized = serde_json::to_string(&records[0]).expect("serialize message");
    assert!(!serialized.contains(&sender_alias));
    assert!(!serialized.contains(&recipient_alias));
}

#[test]
#[serial_test::serial(env)]
fn send_claude_harness_success_delivers_original_via_outbound_boundary() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::ClaudeCode);
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    let home_dir = tempdir.path().join("home");
    let _env = install_home_env(&home_dir);

    let outcome = super::send_mail_with_runtime_impl(
        send_request(tempdir.path()),
        &observability,
        &runtime,
        None,
    )
    .expect("send outcome");

    assert_eq!(outcome.outcome, SendCommandOutcome::Sent);
    assert!(outcome.warnings.is_empty());
    assert!(
        runtime
            .appended_messages
            .lock()
            .expect("append lock")
            .is_empty()
    );
    let deliveries = runtime
        .non_claude_deliveries
        .lock()
        .expect("non-claude deliveries lock");
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].messages.len(), 1);
    assert_eq!(deliveries[0].messages[0].from.as_str(), TEST_SENDER);
    drop(deliveries);
    let events = observability.events.lock().expect("events lock");
    assert!(events.iter().any(|event| {
        event.command == "delivery_policy"
            && event.outcome.as_str() == "delivery_policy.new_message.non_claude_original"
    }));
}

#[test]
#[serial_test::serial(env)]
fn z6_post_write_warning_uses_store_backed_claude_roster() {
    let runtime = send_runtime_with_missing_claude_member();
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    fs::write(tempdir.path().join("config.json"), r#"{"members":[]}"#).expect("config");

    let outcome = super::send_mail_with_runtime_impl(
        send_request(tempdir.path()),
        &observability,
        &runtime,
        None,
    )
    .expect("send outcome");

    assert_eq!(outcome.outcome, SendCommandOutcome::Sent);
    assert_eq!(
        runtime
            .non_claude_deliveries
            .lock()
            .expect("non-claude deliveries lock")
            .len(),
        1
    );
    assert!(outcome.warnings.is_empty(), "{outcome:#?}");
}

#[test]
#[serial_test::serial(env)]
fn z11_empty_atm_roster_failure_is_actionable_without_fallback() {
    let runtime = send_runtime_with_missing_atm_roster_member();
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");

    let error = super::send_mail_with_runtime_impl(
        send_request(tempdir.path()),
        &observability,
        &runtime,
        None,
    )
    .expect_err("empty atm roster must fail");

    assert!(error.is(atm_error::ATM_AGENT_NOT_FOUND));
    assert!(atm_error::render(&error).starts_with(&format!(
        "agent 'recipient' was not found in team '{TEST_TEAM}'"
    )));
    assert!(atm_error::render(&error).contains("Recovery:"));
    assert!(
        runtime
            .appended_messages
            .lock()
            .expect("append lock")
            .is_empty()
    );
    assert!(
        runtime
            .non_claude_deliveries
            .lock()
            .expect("non-claude deliveries lock")
            .is_empty()
    );
}

#[test]
#[serial_test::serial(env)]
fn self_addressed_plain_send_is_rejected_before_persistence() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    let mut request = self_addressed_send_request(tempdir.path());
    request.task_id = None;
    request.summary_override = None;

    let error = super::send_mail_with_runtime_impl(request, &observability, &runtime, None)
        .expect_err("self-addressed send must fail");

    assert!(error.is(atm_error::ATM_SELF_ADDRESSED_SEND_INVALID));
    assert!(atm_error::render(&error).contains("self-addressed messages are invalid ATM input"));
    assert!(
        runtime
            .appended_messages
            .lock()
            .expect("append lock")
            .is_empty()
    );
    assert!(
        runtime
            .non_claude_deliveries
            .lock()
            .expect("non-claude deliveries lock")
            .is_empty()
    );
}

#[test]
#[serial_test::serial(env)]
fn self_addressed_task_assignment_is_persisted_without_delivery() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    let mut request = self_addressed_send_request(tempdir.path());
    request.task_id = Some("SELF-1".parse().expect("task id"));

    let outcome = super::send_mail_with_runtime_impl(request, &observability, &runtime, None)
        .expect("self-addressed task assignment is accepted");

    assert!(outcome.task_id.is_some(), "the assignment creates a task");
    assert_eq!(
        runtime
            .persisted_records
            .lock()
            .expect("records lock")
            .len(),
        1,
        "the task record is persisted"
    );
    assert!(
        runtime
            .persisted_records
            .lock()
            .expect("records lock")
            .iter()
            .all(|record| record.envelope.read),
        "the self-task carrier is born read, so it is never unread"
    );
    assert!(
        runtime
            .non_claude_deliveries
            .lock()
            .expect("non-claude deliveries lock")
            .is_empty(),
        "nothing is delivered to the caller's own pane"
    );
}

#[test]
#[serial_test::serial(env)]
fn plain_file_task_envelope_does_not_infer_requires_ack() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    let task_file = tempdir.path().join("task-envelope.xml");
    fs::write(
        &task_file,
        "<atm-task id=\"AI-ACK-1\"><description>ack immediately</description></atm-task>",
    )
    .expect("task envelope fixture");
    let mut request = send_request(tempdir.path());
    request.message_source = SendMessageSource::File {
        path: task_file,
        message: None,
    };
    request.requires_ack = false;
    request.task_id = None;

    let outcome = super::send_mail_with_runtime_impl(request, &observability, &runtime, None)
        .expect("plain file task envelope send succeeds");

    assert!(!outcome.requires_ack);
    assert!(outcome.task_id.is_none());
    let records = runtime
        .persisted_records
        .lock()
        .expect("records lock")
        .clone();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert!(!record.envelope.requires_ack);
    assert!(record.envelope.pending_ack_at.is_none());
    assert!(record.envelope.task_id.is_none());
}

#[test]
#[serial_test::serial(env)]
fn self_addressed_dry_run_is_rejected_before_reporting_success() {
    let runtime = TestRuntime::new(None, DeliveryHarnessPath::NonClaude);
    let observability = RecordingObservability::default();
    let tempdir = tempdir().expect("tempdir");
    let mut request = self_addressed_send_request(tempdir.path());
    request.to = Some(
        format!(
            "{}@{}",
            TEST_SENDER.to_ascii_uppercase(),
            TEST_TEAM.to_ascii_uppercase()
        )
        .parse()
        .expect("case-variant self address"),
    );
    request.dry_run = true;

    let error = super::send_mail_with_runtime_impl(request, &observability, &runtime, None)
        .expect_err("self-addressed dry-run must fail");

    assert!(error.is(atm_error::ATM_SELF_ADDRESSED_SEND_INVALID));
    assert!(
        runtime
            .appended_messages
            .lock()
            .expect("append lock")
            .is_empty()
    );
    assert!(
        runtime
            .non_claude_deliveries
            .lock()
            .expect("non-claude deliveries lock")
            .is_empty()
    );
}

#[test]
fn process_is_alive_reports_current_process() {
    assert!(process_is_alive(std::process::id()));
}

#[test]
fn send_request_new_rejects_invalid_recipient_before_command_execution() {
    let tempdir = tempdir().expect("tempdir");
    let error = SendRequest::new(
        tempdir.path().to_path_buf(),
        tempdir.path().to_path_buf(),
        ROLE_TEAM_LEAD.parse().expect("caller"),
        "../evil",
        TEST_TEAM.parse().expect("team"),
        SendMessageSource::Inline("hello".to_string()),
        None,
        false,
        None,
        false,
    )
    .expect_err("invalid address");

    assert!(atm_error::render(&error).contains("agent name"));
}

#[test]
fn send_request_new_rejects_invalid_caller_team_before_command_execution() {
    let error: Error = "../evil".parse::<TeamName>().expect_err("invalid team");

    assert!(atm_error::render(&error).contains("team name"));
}

#[test]
fn resolve_recipient_forwards_member_token_without_config_alias_resolution() {
    let config = AtmConfig::default();

    let recipient = super::resolve_recipient(
        &"tl".parse().expect("address"),
        &TEST_TEAM.parse().expect("team"),
        Some(&config),
    )
    .expect("recipient");

    assert_eq!(recipient.agent.as_str(), "tl");
}

#[test]
fn prepare_threaded_message_reopens_ack_for_ack_required_thread() {
    let root_id = AtmMessageId::new();
    let mut root = message(TEST_SENDER, root_id, None, None);
    root.requires_ack = true;
    root.acknowledged_at = Some(IsoTimestamp::now());
    let mut update = message(
        TEST_SENDER,
        AtmMessageId::new(),
        Some(root_id),
        Some(ThreadMode::AddDetails),
    );

    prepare_threaded_message(&mut update, &[root]).expect("prepare update");

    assert!(update.pending_ack_at.is_some());
    assert!(update.acknowledged_at.is_none());
}

#[test]
fn prepare_threaded_message_reopens_ack_for_ack_required_supersede_thread() {
    let root_id = AtmMessageId::new();
    let mut root = message(TEST_SENDER, root_id, None, None);
    root.requires_ack = true;
    root.acknowledged_at = Some(IsoTimestamp::now());
    let mut update = message(
        TEST_SENDER,
        AtmMessageId::new(),
        Some(root_id),
        Some(ThreadMode::Supersede),
    );

    prepare_threaded_message(&mut update, &[root]).expect("prepare update");

    assert!(update.pending_ack_at.is_some());
    assert!(update.acknowledged_at.is_none());
}

#[test]
fn prepare_threaded_message_rejects_non_originating_sender() {
    let root_id = AtmMessageId::new();
    let root = message(TEST_SENDER, root_id, None, None);
    let mut update = message(
        ROLE_TEAM_LEAD,
        AtmMessageId::new(),
        Some(root_id),
        Some(ThreadMode::Supersede),
    );
    let error = prepare_threaded_message(&mut update, &[root]).expect_err("different sender");
    assert!(atm_error::render(&error).contains("original sender"));
}
