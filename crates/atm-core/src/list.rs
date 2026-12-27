use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::address::AgentAddress;
#[cfg(any(test, feature = "test-utils"))]
use crate::boundary;
use crate::error::AtmError;
#[cfg(any(test, feature = "test-utils"))]
use crate::mailbox::source::ResolvedTarget;
use crate::mailbox::source::resolve_target;
#[cfg(any(test, feature = "test-utils"))]
use crate::mailbox::source::validate_target_member_in_roster;
#[cfg(any(test, feature = "test-utils"))]
use crate::observability::ObservabilityPort;
#[cfg(any(test, feature = "test-utils"))]
use crate::read::ClassifiedMessage;
use crate::read::{BucketCounts, normalize_contains_filter};
#[cfg(any(test, feature = "test-utils"))]
use crate::read::{
    filters,
    metadata_selection::{
        classify_mailbox_metadata_rows, filter_metadata_backed_contains_candidates,
        sort_and_limit_selected,
    },
    selection::{bucket_counts_for, logical_current_messages, select_classified_messages},
};
use crate::schema::AtmMessageId;
use crate::service_runtime::LocalServiceRuntime;
#[cfg(any(test, feature = "test-utils"))]
use crate::service_runtime::RetainedServiceRuntime;
#[cfg(any(test, feature = "test-utils"))]
use crate::service_runtime_store::RetainedMailboxRuntime;
#[cfg(any(test, feature = "test-utils"))]
use crate::service_runtime_store::default_runtime;
use crate::types::{AgentName, CommandAction, IsoTimestamp, ReadSelection, TaskId, TeamName};
use atm_storage::PromptHandoff;
use atm_storage::contract::{TaskEventRow, TaskRow};

const DEFAULT_LIST_LIMIT: usize = 200;
const MAX_LIST_LIMIT: usize = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListQuery {
    pub home_dir: PathBuf,
    pub current_dir: PathBuf,
    pub caller_identity: AgentName,
    pub caller_team: TeamName,
    pub target_address: Option<AgentAddress>,
    pub selection_mode: ReadSelection,
    pub seen_state_filter: bool,
    pub limit: Option<usize>,
    pub sender_filter: Option<AgentName>,
    pub timestamp_filter: Option<IsoTimestamp>,
    pub task_filter: Option<TaskId>,
    pub contains_filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_ledger: Option<TaskLedgerQuery>,
}

/// Storage-neutral selection for one task-ledger CLI surface.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum TaskLedgerQuery {
    Tasks {
        member: Option<AgentName>,
    },
    Events {
        task_id: TaskId,
        member: Option<AgentName>,
    },
    History {
        member: Option<AgentName>,
        limit: usize,
    },
}

impl ListQuery {
    /// Replaces caller-supplied filesystem roots with the daemon-owned root
    /// before a request crosses the long-lived service boundary.
    #[must_use]
    pub fn with_daemon_paths(mut self, daemon_home: PathBuf) -> Self {
        self.home_dir = daemon_home.clone();
        self.current_dir = daemon_home;
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        home_dir: PathBuf,
        current_dir: PathBuf,
        caller_identity: AgentName,
        target_address: Option<&str>,
        caller_team: TeamName,
        selection_mode: ReadSelection,
        seen_state_filter: bool,
        limit: Option<usize>,
        sender_filter: Option<&str>,
        timestamp_filter: Option<IsoTimestamp>,
        task_filter: Option<&str>,
        contains_filter: Option<&str>,
    ) -> Result<Self, AtmError> {
        let limit = normalize_limit(limit)?;
        Ok(Self {
            home_dir,
            current_dir,
            caller_identity,
            caller_team,
            target_address: target_address.map(str::parse).transpose()?,
            selection_mode,
            seen_state_filter,
            limit,
            sender_filter: sender_filter.map(str::parse).transpose()?,
            timestamp_filter,
            task_filter: task_filter.map(str::parse).transpose()?,
            contains_filter: normalize_contains_filter(contains_filter)?,
            task_ledger: None,
        })
    }

    /// Selects a task-ledger view instead of the ordinary mailbox projection.
    #[must_use]
    pub fn with_task_ledger(mut self, task_ledger: TaskLedgerQuery) -> Self {
        self.task_ledger = Some(task_ledger);
        self
    }
}

/// Canonicalizes every roster alias carried by a list request before the
/// request reaches either the mailbox reader or task-ledger reader. This keeps
/// mailbox filters and durable task/audit actor filters on the canonical
/// roster identity.
pub fn canonicalize_roster_aliases<F>(query: &mut ListQuery, mut resolve_member: F)
where
    F: FnMut(&TeamName, &AgentName, bool) -> Option<(TeamName, AgentName)>,
{
    if let Some((team, member)) = resolve_member(&query.caller_team, &query.caller_identity, true) {
        query.caller_team = team;
        query.caller_identity = member;
    }

    let target_team = query
        .target_address
        .as_ref()
        .and_then(|address| address.team().cloned())
        .unwrap_or_else(|| query.caller_team.clone());
    let explicit_team = query
        .target_address
        .as_ref()
        .is_some_and(|address| address.team().is_some());
    if let Some(target) = query.target_address.as_ref()
        && let Some((team, member)) = resolve_member(&target_team, target.agent(), !explicit_team)
        && let Ok(canonical_address) = AgentAddress::new(
            member,
            target.chat_id().cloned(),
            Some(team),
            target.host().cloned(),
        )
    {
        query.target_address = Some(canonical_address);
    }
    if let Some(sender) = query.sender_filter.as_mut()
        && let Some((_, member)) = resolve_member(&target_team, sender, !explicit_team)
    {
        *sender = member;
    }
    if let Some(task_ledger) = query.task_ledger.as_mut() {
        let member = match task_ledger {
            TaskLedgerQuery::Tasks { member }
            | TaskLedgerQuery::Events { member, .. }
            | TaskLedgerQuery::History { member, .. } => member,
        };
        if let Some(candidate) = member
            && let Some((_, canonical)) = resolve_member(&query.caller_team, candidate, true)
        {
            *candidate = canonical;
        }
    }
}

fn normalize_limit(limit: Option<usize>) -> Result<Option<usize>, AtmError> {
    match limit {
        Some(0) => Err(AtmError::validation(
            "list limit must be at least 1".to_string(),
        )),
        Some(value) if value > MAX_LIST_LIMIT => Err(AtmError::validation(format!(
            "list limit exceeds the {} row maximum",
            MAX_LIST_LIMIT
        ))),
        Some(value) => Ok(Some(value)),
        None => Ok(Some(DEFAULT_LIST_LIMIT)),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListRow {
    #[serde(default)]
    pub message_id: Option<AtmMessageId>,
    pub summary: String,
    pub from: AgentName,
    pub timestamp: IsoTimestamp,
    pub read: bool,
    pub pending_ack: bool,
    pub task_id: Option<TaskId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListOutcome {
    pub action: CommandAction,
    pub team: TeamName,
    pub agent: AgentName,
    pub selection_mode: ReadSelection,
    pub history_collapsed: bool,
    pub count: usize,
    pub rows: Vec<ListRow>,
    pub bucket_counts: BucketCounts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_rows: Vec<TaskRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_event_rows: Vec<TaskEventRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<PromptHandoff>,
}

/// Prepared, storage-neutral list command for the Tokio mailbox reader lane.
/// Target resolution and list policy live here rather than in an HTTP handler.
#[derive(Debug, Clone)]
pub struct AsyncListCommand {
    scope: atm_storage::MailboxScope,
    selection: crate::read::selection::MailboxSelectionRequest,
    explicit_target: bool,
    selection_mode: ReadSelection,
    limit: Option<usize>,
    loads_seen_watermark: bool,
}

impl AsyncListCommand {
    #[must_use]
    pub fn scope(&self) -> &atm_storage::MailboxScope {
        &self.scope
    }

    #[must_use]
    pub fn selection(&self) -> &crate::read::selection::MailboxSelectionRequest {
        &self.selection
    }

    #[must_use]
    pub fn explicit_target(&self) -> bool {
        self.explicit_target
    }

    #[must_use]
    pub fn requires_seen_watermark(&self) -> bool {
        self.loads_seen_watermark
    }

    /// SQL may own the limit only when no subsequent in-memory filter or
    /// selection policy could change which rows appear on the page.
    #[must_use]
    pub fn pushdown_limit(&self) -> Option<usize> {
        (self.selection_mode == ReadSelection::All
            && self.selection.sender_filter.is_none()
            && self.selection.participant_filter.is_none()
            && self.selection.timestamp_filter.is_none()
            && self.selection.task_filter.is_none()
            && self.selection.contains_filter.is_none()
            && self.selection.message_id_filter.is_none())
        .then_some(self.limit)
        .flatten()
    }

    #[must_use]
    pub fn with_seen_watermark(mut self, seen_watermark: Option<IsoTimestamp>) -> Self {
        self.selection.seen_watermark = seen_watermark;
        self
    }
}

/// Prepares daemon list policy without accessing caller-owned paths or a
/// synchronous storage runtime.
pub fn prepare_async_list(query: &ListQuery) -> Result<AsyncListCommand, AtmError> {
    let target = resolve_target(
        query.target_address.as_ref(),
        &query.caller_identity,
        &query.caller_team,
        None,
    )?;
    let loads_seen_watermark =
        query.seen_state_filter && query.selection_mode != ReadSelection::All;
    Ok(AsyncListCommand {
        scope: atm_storage::MailboxScope::new(target.team, target.agent),
        selection: crate::read::selection::MailboxSelectionRequest {
            selection_mode: query.selection_mode,
            seen_watermark: None,
            message_id_filter: None,
            sender_filter: query.sender_filter.clone(),
            participant_filter: None,
            timestamp_filter: query.timestamp_filter,
            task_filter: query.task_filter.clone(),
            contains_filter: query.contains_filter.clone(),
        },
        explicit_target: target.explicit,
        selection_mode: query.selection_mode,
        limit: query.limit,
        loads_seen_watermark,
    })
}

/// Assembles a protocol list response after the async runtime has performed
/// bounded roster/seen-state projection and reader-lane selection.
#[must_use]
pub fn complete_async_list(
    command: &AsyncListCommand,
    mut selection: crate::read::selection::MailboxSelectionResult,
) -> ListOutcome {
    crate::read::selection::sort_and_limit_mailbox_selection(
        &mut selection.selected,
        command.limit,
    );
    let rows = selection
        .selected
        .iter()
        .map(|message| ListRow {
            message_id: message.envelope.message_id,
            summary: message.envelope.summary.clone().unwrap_or_default(),
            from: message.envelope.from.clone(),
            timestamp: message.envelope.timestamp,
            read: message.envelope.read,
            pending_ack: matches!(
                atm_storage::derive_ack_requirement(&message.envelope),
                atm_storage::AckRequirementState::RequiredPending
            ),
            task_id: message.envelope.task_id.clone(),
        })
        .collect::<Vec<_>>();
    ListOutcome {
        action: CommandAction::List,
        team: command.scope.team.clone(),
        agent: command.scope.agent.clone(),
        selection_mode: command.selection_mode,
        history_collapsed: command.selection_mode != ReadSelection::All
            && selection.bucket_counts.history > 0,
        count: rows.len(),
        rows,
        bucket_counts: selection.bucket_counts,
        task_rows: Vec::new(),
        task_event_rows: Vec::new(),
        handoffs: Vec::new(),
    }
}

/// Reads one task-ledger view through the bounded storage-owned async reader
/// lane used by the daemon/HTTP runtime.
pub async fn list_task_ledger_with_runtime_async(
    query: ListQuery,
    runtime: &LocalServiceRuntime,
    deadline: atm_storage::ReadDeadline,
) -> Result<ListOutcome, AtmError> {
    let task_ledger = query
        .task_ledger
        .clone()
        .ok_or_else(|| AtmError::validation("task ledger list requires a task-ledger selection"))?;
    let reader = runtime.async_task_ledger_reader()?;
    let (task_rows, task_event_rows, handoffs) = match (task_ledger, query.task_filter.clone()) {
        (TaskLedgerQuery::Tasks { member }, Some(task_id)) => {
            let row = reader
                .load_task(query.caller_team.clone(), task_id, deadline)
                .await
                .map_err(AtmError::from)?
                .filter(|row| member.as_ref().is_none_or(|agent| &row.assignee == agent));
            (row.into_iter().collect(), Vec::new(), Vec::new())
        }
        (TaskLedgerQuery::Tasks { member }, None) => (
            reader
                .list_tasks(query.caller_team.clone(), member, deadline)
                .await
                .map_err(AtmError::from)?,
            Vec::new(),
            Vec::new(),
        ),
        (TaskLedgerQuery::Events { task_id, member }, _) => {
            let task_event_rows = reader
                .list_task_events(query.caller_team.clone(), task_id.clone(), member, deadline)
                .await
                .map_err(AtmError::from)?;
            let handoffs = reader
                .list_prompt_handoffs(query.caller_team.clone(), task_id, deadline)
                .await
                .map_err(AtmError::from)?;
            (Vec::new(), task_event_rows, handoffs)
        }
        (TaskLedgerQuery::History { member, limit }, _) => {
            // Server-side enforcement: `history.rs::resolved_limit` already
            // rejects 0 and MAX_TASK_PAGE_LIMIT client-side, but this request
            // can also be built directly (peer/graft callers, other future
            // clients), so the bound is re-checked at this boundary too.
            // Reuses the same `TaskPage` ceiling `atm task list`/`events` use.
            let crate::task_query::TaskPage::Bounded { limit } =
                crate::task_query::TaskPage::bounded(limit)?
            else {
                unreachable!("TaskPage::bounded always returns Bounded on success")
            };
            let task_rows = reader
                .list_task_history(query.caller_team.clone(), member, limit, deadline)
                .await
                .map_err(AtmError::from)?;
            let task_ids = task_rows
                .iter()
                .map(|row| row.task_id.clone())
                .collect::<Vec<_>>();
            let task_event_rows = reader
                .list_task_events_for_tasks(query.caller_team.clone(), task_ids, deadline)
                .await
                .map_err(AtmError::from)?;
            (task_rows, task_event_rows, Vec::new())
        }
    };
    Ok(build_task_ledger_outcome(
        query,
        task_rows,
        task_event_rows,
        handoffs,
    ))
}

fn build_task_ledger_outcome(
    query: ListQuery,
    mut task_rows: Vec<TaskRow>,
    mut task_event_rows: Vec<TaskEventRow>,
    handoffs: Vec<PromptHandoff>,
) -> ListOutcome {
    task_rows.sort_by(|left, right| right.assigned_at.cmp(&left.assigned_at));
    task_event_rows.sort_by_key(|row| row.seq);
    ListOutcome {
        action: CommandAction::List,
        team: query.caller_team,
        agent: query.caller_identity,
        selection_mode: query.selection_mode,
        history_collapsed: false,
        count: task_rows.len() + task_event_rows.len() + handoffs.len(),
        rows: Vec::new(),
        bucket_counts: BucketCounts {
            unread: 0,
            pending_ack: 0,
            history: 0,
        },
        task_rows,
        task_event_rows,
        handoffs,
    }
}

#[cfg(any(test, feature = "test-utils"))]
pub fn list_mail(
    query: ListQuery,
    observability: &dyn ObservabilityPort,
) -> Result<ListOutcome, AtmError> {
    let runtime = default_runtime()?;
    list_mail_with_runtime_impl(query, observability, &runtime)
}

#[cfg(any(test, feature = "test-utils"))]
pub fn list_mail_with_runtime(
    query: ListQuery,
    observability: &dyn ObservabilityPort,
    runtime: &LocalServiceRuntime,
) -> Result<ListOutcome, AtmError> {
    list_mail_with_runtime_impl(query, observability, runtime)
}

#[cfg(any(test, feature = "test-utils"))]
fn list_mail_with_runtime_impl<R: RetainedServiceRuntime + RetainedMailboxRuntime>(
    mut query: ListQuery,
    _observability: &dyn ObservabilityPort,
    runtime: &R,
) -> Result<ListOutcome, AtmError> {
    canonicalize_roster_aliases(&mut query, |team, member, allow_database_wide_alias| {
        runtime.resolve_roster_member_at_ingress(team, member, allow_database_wide_alias)
    });
    let contains_needle = query.contains_filter.as_deref();
    let target = resolve_list_target(&query, runtime)?;

    let seen_watermark = if query.seen_state_filter && query.selection_mode != ReadSelection::All {
        runtime.load_seen_watermark(&query.home_dir, &target.team, &target.agent)?
    } else {
        None
    };

    let storage_bucket_counts = runtime.query_mailbox_bucket_counts(&target.team, &target.agent)?;
    let metadata_limit = metadata_limit_for_list(&query, storage_bucket_counts.is_some());
    let metadata_rows = runtime.query_mailbox_metadata_rows(
        &query.home_dir,
        &target.team,
        &target.agent,
        metadata_limit,
    )?;
    let classified_all = classify_mailbox_metadata_rows(&metadata_rows);
    let logical_current = logical_current_messages(classified_all);
    let bucket_counts = storage_bucket_counts
        .map(|counts| BucketCounts {
            unread: counts.unread,
            pending_ack: counts.pending_ack,
            history: counts.history,
        })
        .unwrap_or_else(|| bucket_counts_for(&logical_current));
    let filtered = apply_list_filters(
        logical_current,
        query.sender_filter.as_ref(),
        query.timestamp_filter,
        query.task_filter.as_ref(),
    );
    let selected = select_classified_messages(&filtered, query.selection_mode, seen_watermark);
    let mut selected = filter_metadata_backed_contains_candidates(
        runtime,
        &query.home_dir,
        &target.team,
        &target.agent,
        &metadata_rows,
        selected,
        contains_needle,
    )?;
    sort_and_limit_selected(&mut selected, query.limit);

    render_selected_messages(runtime, &mut selected)?;

    let rows = selected
        .iter()
        .map(list_row_from_message)
        .collect::<Vec<_>>();
    let history_collapsed = query.selection_mode != ReadSelection::All && bucket_counts.history > 0;

    Ok(ListOutcome {
        action: CommandAction::List,
        team: target.team,
        agent: target.agent,
        selection_mode: query.selection_mode,
        history_collapsed,
        count: rows.len(),
        rows,
        bucket_counts,
        task_rows: Vec::new(),
        task_event_rows: Vec::new(),
        handoffs: Vec::new(),
    })
}

#[cfg(any(test, feature = "test-utils"))]
fn resolve_list_target<R: RetainedServiceRuntime>(
    query: &ListQuery,
    runtime: &R,
) -> Result<ResolvedTarget, AtmError> {
    let config = runtime.load_config(&query.current_dir)?;
    let target = resolve_target(
        query.target_address.as_ref(),
        &query.caller_identity,
        &query.caller_team,
        config.as_ref(),
    )?;
    validate_target_member_in_roster(runtime, &target)?;
    Ok(target)
}

#[cfg(any(test, feature = "test-utils"))]
fn render_selected_messages<R: RetainedMailboxRuntime>(
    runtime: &R,
    selected: &mut [ClassifiedMessage],
) -> Result<(), AtmError> {
    for message in selected {
        let key = boundary::MessageKey::new(message.source_path.to_string_lossy().into_owned())?;
        message.envelope =
            runtime.render_message_body(&key, message.envelope.message_id, &message.envelope)?;
    }
    Ok(())
}

#[cfg(any(test, feature = "test-utils"))]
fn metadata_limit_for_list(query: &ListQuery, storage_counts_available: bool) -> Option<usize> {
    // The normal list view has no metadata predicates. Its bounded display
    // window requires a backend aggregate; otherwise fallback counting needs
    // full metadata. Predicate/contains views always retain full candidates.
    storage_counts_available
        .then(|| {
            (query.sender_filter.is_none()
                && query.timestamp_filter.is_none()
                && query.task_filter.is_none()
                && query.contains_filter.is_none())
            .then_some(query.limit)
            .flatten()
        })
        .flatten()
}

#[cfg(any(test, feature = "test-utils"))]
fn apply_list_filters(
    messages: Vec<ClassifiedMessage>,
    sender_filter: Option<&AgentName>,
    timestamp_filter: Option<IsoTimestamp>,
    task_filter: Option<&TaskId>,
) -> Vec<ClassifiedMessage> {
    filters::apply_task_filter(
        filters::apply_timestamp_filter(
            filters::apply_sender_filter(messages, sender_filter),
            timestamp_filter,
        ),
        task_filter,
    )
}

#[cfg(any(test, feature = "test-utils"))]
fn list_row_from_message(message: &ClassifiedMessage) -> ListRow {
    ListRow {
        message_id: message.envelope.message_id,
        summary: message
            .envelope
            .summary
            .as_deref()
            .unwrap_or_default()
            .to_string(),
        from: message.envelope.from.clone(),
        timestamp: message.envelope.timestamp,
        read: message.envelope.read,
        pending_ack: matches!(
            atm_storage::derive_ack_requirement(&message.envelope),
            atm_storage::AckRequirementState::RequiredPending
        ),
        task_id: message.envelope.task_id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::Map;
    use tempfile::tempdir;

    use super::{
        ListQuery, TaskLedgerQuery, apply_list_filters, canonicalize_roster_aliases,
        list_mail_with_runtime_impl, logical_current_messages,
    };
    use crate::boundary::{self, MessageKey, RosterHarness, RosterMemberKind};
    use crate::error::AtmError;
    use crate::observability::NullObservability;
    use crate::read::ClassifiedMessage;
    use crate::read::filters;
    use crate::schema::{AtmMessageId, InboxMessage, ThreadMode};
    use crate::service_runtime::RetainedServiceRuntime;
    #[cfg(any(test, feature = "test-utils"))]
    use crate::service_runtime_store::RetainedMailboxRuntime;
    use crate::test_support::{ROLE_TEAM_LEAD, TEST_SENDER, TEST_TEAM};
    use crate::types::{
        AgentName, DisplayBucket, IsoTimestamp, MessageClass, ReadSelection, TaskId, TeamName,
    };

    fn classified_message(
        text: &str,
        message_id: AtmMessageId,
        parent_message_id: Option<AtmMessageId>,
        thread_mode: Option<ThreadMode>,
        source_index: usize,
    ) -> ClassifiedMessage {
        ClassifiedMessage {
            source_index: source_index.into(),
            source_path: PathBuf::from("recipient.json"),
            bucket: DisplayBucket::Unread,
            class: MessageClass::Unread,
            envelope: InboxMessage {
                from: TEST_SENDER.parse::<AgentName>().expect("agent"),
                source_chat_id: None,
                text: text.to_string(),
                timestamp: IsoTimestamp::now(),
                read: false,
                source_team: Some(TEST_TEAM.parse::<TeamName>().expect("team")),
                destination_chat_id: None,
                summary: None,
                message_id: Some(message_id),
                requires_ack: false,
                pending_ack_at: None,
                acknowledged_at: None,
                acknowledges_message_id: None,
                parent_message_id,
                thread_mode,
                expires_at: None,
                task_id: None::<TaskId>,
                placement: None,
                task_op: None,
                task_complete: None,
                extra: Map::new(),
            },
        }
    }

    #[test]
    fn unique_name_d16_list_aliases_are_canonicalized_before_reader_and_task_ledger() {
        let root = tempdir().expect("root");
        let team: TeamName = TEST_TEAM.parse().expect("team");
        let canonical: AgentName = ROLE_TEAM_LEAD.parse().expect("canonical");
        let mut query = ListQuery::new(
            root.path().to_path_buf(),
            root.path().to_path_buf(),
            "atm-lead".parse().expect("caller alias"),
            Some("atm-lead"),
            team.clone(),
            ReadSelection::All,
            false,
            None,
            Some("atm-lead"),
            None,
            None,
            None,
        )
        .expect("query")
        .with_task_ledger(TaskLedgerQuery::Tasks {
            member: Some("atm-lead".parse().expect("member alias")),
        });

        canonicalize_roster_aliases(&mut query, |addressed, candidate, _| {
            (candidate.as_str() == "atm-lead").then(|| (addressed.clone(), canonical.clone()))
        });

        assert_eq!(query.caller_identity, canonical);
        assert_eq!(
            query.target_address.as_ref().map(|address| address.agent()),
            Some(&canonical)
        );
        assert_eq!(query.sender_filter.as_ref(), Some(&canonical));
        assert_eq!(
            query.task_ledger,
            Some(TaskLedgerQuery::Tasks {
                member: Some(canonical),
            })
        );
    }

    /// D4 pinned wire-compat fixture (ADR-061): `TaskLedgerQuery::History`
    /// as shipped in `HTTP_API_VERSION` 1.10.0 (issue #1599). The fixture is
    /// a literal byte-for-byte string, not generated from the current type,
    /// so an accidental field rename or type change on `History` is caught
    /// here even though the type it decodes into still compiles.
    ///
    /// No-Claim: this proves the 1.10.0 wire shape still decodes; it does
    /// not prove any particular HTTP route or CLI command still calls it
    /// correctly (`task_ledger_cli.rs` covers that end to end).
    #[test]
    fn pinned_1_10_0_history_query_fixture_decodes() {
        let no_member = r#"{"History":{"member":null,"limit":10}}"#;
        let decoded: TaskLedgerQuery =
            serde_json::from_str(no_member).expect("1.10.0 history fixture decodes");
        assert_eq!(
            decoded,
            TaskLedgerQuery::History {
                member: None,
                limit: 10
            }
        );

        let with_member = r#"{"History":{"member":"alice","limit":25}}"#;
        let decoded_with_member: TaskLedgerQuery =
            serde_json::from_str(with_member).expect("1.10.0 history+member fixture decodes");
        assert_eq!(
            decoded_with_member,
            TaskLedgerQuery::History {
                member: Some("alice".parse().expect("agent")),
                limit: 25
            }
        );
    }

    #[test]
    fn logical_current_messages_preserves_parent_context_for_add_details() {
        let root_id = AtmMessageId::new();
        let detail_id = AtmMessageId::new();
        let current = logical_current_messages(vec![
            classified_message("root context", root_id, None, None, 0),
            classified_message(
                "follow-up detail",
                detail_id,
                Some(root_id),
                Some(ThreadMode::AddDetails),
                1,
            ),
        ]);

        assert_eq!(current.len(), 1);
        assert_eq!(current[0].envelope.message_id, Some(detail_id));
        assert_eq!(current[0].envelope.text, "root context\n\nfollow-up detail");
    }

    #[test]
    fn list_contains_filter_drops_superseded_parent_context() {
        let root_id = AtmMessageId::new();
        let supersede_id = AtmMessageId::new();
        let current = logical_current_messages(vec![
            classified_message("root context", root_id, None, None, 0),
            classified_message(
                "replacement instruction",
                supersede_id,
                Some(root_id),
                Some(ThreadMode::Supersede),
                1,
            ),
        ]);

        let filtered = filters::apply_contains_filter(
            apply_list_filters(current, None, None, None),
            Some("root context"),
        );

        assert!(filtered.is_empty());
    }

    struct ListRuntime {
        roster_present: bool,
        metadata_rows: TestMetadataRows,
        message_records: HashMap<MessageKey, boundary::Message>,
        load_message_record_count: Arc<AtomicUsize>,
        metadata_query_limits: Arc<Mutex<Vec<Option<usize>>>>,
    }

    enum TestMetadataRows {
        Static(Vec<boundary::MailboxMetadataRow>),
        Generated(usize),
    }

    impl TestMetadataRows {
        fn query(&self, limit: Option<usize>) -> Vec<boundary::MailboxMetadataRow> {
            match self {
                Self::Static(rows) => rows
                    .iter()
                    .take(limit.unwrap_or(usize::MAX))
                    .cloned()
                    .collect(),
                Self::Generated(count) => (0..limit.unwrap_or(*count).min(*count))
                    .map(generated_metadata_row)
                    .collect(),
            }
        }
    }

    impl crate::boundary::sealed::Sealed for ListRuntime {}

    impl RetainedServiceRuntime for ListRuntime {
        fn load_config(
            &self,
            _current_dir: &Path,
        ) -> Result<Option<crate::config::AtmConfig>, AtmError> {
            Ok(None)
        }

        fn inbox_path(
            &self,
            _home_dir: &Path,
            _team: &TeamName,
            _agent: &AgentName,
        ) -> Result<PathBuf, AtmError> {
            unreachable!("list roster-truth tests do not resolve inbox paths")
        }

        fn load_seen_watermark(
            &self,
            _home_dir: &Path,
            _team: &TeamName,
            _agent: &AgentName,
        ) -> Result<Option<IsoTimestamp>, AtmError> {
            Ok(None)
        }

        fn save_seen_watermark(
            &self,
            _home_dir: &Path,
            _team: &TeamName,
            _agent: &AgentName,
            _timestamp: IsoTimestamp,
        ) -> Result<(), AtmError> {
            Ok(())
        }

        fn deliver_non_claude_payloads(
            &self,
            _recipient: &crate::delivery_policy::DeliveryRecipientSnapshot,
            _messages: &[InboxMessage],
        ) -> Result<(), AtmError> {
            unreachable!("list roster-truth tests do not route outbound payloads")
        }

        fn load_roster_member(
            &self,
            team: &TeamName,
            agent: &AgentName,
        ) -> Option<boundary::RosterEntry> {
            self.roster_present.then(|| boundary::RosterEntry {
                team_name: team.clone(),
                agent_name: agent.clone(),
                member_kind: RosterMemberKind::Permanent,
                harness: RosterHarness::ClaudeCode,
                agent_type: crate::schema::AgentType::default(),
                model: crate::types::ModelName::default(),
                recipient_pane_id: None,
                metadata_json: Map::new(),
            })
        }

        fn load_team_roster(&self, _team: &TeamName) -> Vec<boundary::RosterEntry> {
            Vec::new()
        }
    }

    impl RetainedMailboxRuntime for ListRuntime {
        fn acknowledge_message_atomically(
            &self,
            _source: &atm_storage::contract::AcknowledgementSource,
            _builder: std::sync::Arc<dyn atm_storage::contract::AcknowledgementReplyBuilder>,
        ) -> Result<atm_storage::contract::AcknowledgementCommit, AtmError> {
            unreachable!("list roster-truth tests do not admit acknowledgements")
        }

        fn admit_message_record_with_outcome(
            &self,
            _home_dir: &Path,
            _record: boundary::Message,
            _provenance: atm_storage::MessageWriteOrigin,
        ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, AtmError>
        {
            unreachable!("list roster-truth tests do not admit messages")
        }

        fn query_mailbox_metadata_rows(
            &self,
            _home_dir: &Path,
            _team: &TeamName,
            _agent: &AgentName,
            limit: Option<usize>,
        ) -> Result<Vec<boundary::MailboxMetadataRow>, AtmError> {
            self.metadata_query_limits
                .lock()
                .expect("metadata query limits lock")
                .push(limit);
            Ok(self.metadata_rows.query(limit))
        }

        fn load_message_record(
            &self,
            _home_dir: &Path,
            _team: &TeamName,
            _agent: &AgentName,
            message_key: &boundary::MessageKey,
        ) -> Result<Option<boundary::Message>, AtmError> {
            self.load_message_record_count
                .fetch_add(1, Ordering::SeqCst);
            Ok(self.message_records.get(message_key).cloned())
        }

        fn persist_message_record(&self, _record: boundary::Message) -> Result<(), AtmError> {
            unreachable!("list roster-truth tests do not persist message records")
        }

        fn persist_message_state(
            &self,
            _state: boundary::MailMessageState,
        ) -> Result<(), AtmError> {
            unreachable!("list roster-truth tests do not persist message state")
        }
    }

    fn list_query(home_dir: PathBuf, current_dir: PathBuf) -> ListQuery {
        let target = format!("recipient@{TEST_TEAM}");
        ListQuery::new(
            home_dir,
            current_dir,
            TEST_SENDER.parse().expect("caller"),
            Some(&target),
            TEST_TEAM.parse().expect("team"),
            ReadSelection::All,
            false,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("list query")
    }

    fn metadata_row(
        text: &str,
        summary: Option<&str>,
        from: &str,
    ) -> (boundary::MailboxMetadataRow, boundary::Message) {
        let message_id = AtmMessageId::new();
        let message_key = MessageKey::new(format!("atm:{message_id}")).expect("message key");
        let envelope = InboxMessage {
            from: from.parse::<AgentName>().expect("agent"),
            source_chat_id: None,
            text: text.to_string(),
            timestamp: IsoTimestamp::now(),
            read: false,
            source_team: Some(TEST_TEAM.parse::<TeamName>().expect("team")),
            destination_chat_id: None,
            summary: summary.map(str::to_string),
            message_id: Some(message_id),
            requires_ack: false,
            pending_ack_at: None,
            acknowledged_at: None,
            acknowledges_message_id: None,
            parent_message_id: None,
            thread_mode: None,
            expires_at: None,
            task_id: None,
            placement: None,
            task_op: None,
            task_complete: None,
            extra: Map::new(),
        };
        (
            boundary::MailboxMetadataRow {
                message_key: message_key.clone(),
                message_id: Some(message_id),
                parent_message_id: None,
                thread_mode: None,
                from_agent: from.parse::<AgentName>().expect("agent"),
                source_chat_id: None,
                destination_chat_id: None,
                summary: summary.map(str::to_string),
                message_at: envelope.timestamp,
                read: false,
                requires_ack: false,
                pending_ack: false,
                acknowledged_at: None,
                expires_at: None,
                task_id: None,
            },
            boundary::Message {
                team: TEST_TEAM.parse::<TeamName>().expect("team"),
                agent: "recipient".parse::<AgentName>().expect("agent"),
                message_key,
                envelope,
            },
        )
    }

    const LARGE_MAILBOX_ROW_COUNT: usize = 500_000;

    fn generated_metadata_row(index: usize) -> boundary::MailboxMetadataRow {
        let pending_ack =
            (LARGE_MAILBOX_ROW_COUNT - 4..LARGE_MAILBOX_ROW_COUNT - 2).contains(&index);
        let read = index >= LARGE_MAILBOX_ROW_COUNT - 2;
        boundary::MailboxMetadataRow {
            message_key: MessageKey::new(format!("atm:scale-{index}")).expect("message key"),
            message_id: None,
            parent_message_id: None,
            thread_mode: None,
            from_agent: AgentName::from_validated(TEST_SENDER),
            source_chat_id: None,
            destination_chat_id: None,
            summary: None,
            message_at: IsoTimestamp::now(),
            read,
            requires_ack: pending_ack,
            pending_ack,
            acknowledged_at: None,
            expires_at: None,
            task_id: None,
        }
    }

    fn runtime_with_messages(
        _tempdir: &tempfile::TempDir,
        rows_and_messages: Vec<(boundary::MailboxMetadataRow, boundary::Message)>,
        roster_present: bool,
    ) -> (ListRuntime, Arc<AtomicUsize>) {
        let load_message_record_count = Arc::new(AtomicUsize::new(0));
        let (metadata_rows, message_records): (Vec<_>, Vec<_>) = rows_and_messages
            .into_iter()
            .map(|(row, message)| {
                let key = row.message_key.clone();
                (row, (key, message))
            })
            .unzip();
        (
            ListRuntime {
                roster_present,
                metadata_rows: TestMetadataRows::Static(metadata_rows),
                message_records: message_records.into_iter().collect(),
                load_message_record_count: load_message_record_count.clone(),
                metadata_query_limits: Arc::new(Mutex::new(Vec::new())),
            },
            load_message_record_count,
        )
    }

    #[test]
    fn list_mail_uses_atm_roster_truth_for_explicit_targets() {
        let tempdir = tempdir().expect("tempdir");
        let runtime = ListRuntime {
            roster_present: true,
            metadata_rows: TestMetadataRows::Static(Vec::new()),
            message_records: HashMap::new(),
            load_message_record_count: Arc::new(AtomicUsize::new(0)),
            metadata_query_limits: Arc::new(Mutex::new(Vec::new())),
        };

        let outcome = list_mail_with_runtime_impl(
            list_query(tempdir.path().to_path_buf(), tempdir.path().to_path_buf()),
            &NullObservability,
            &runtime,
        )
        .expect("list outcome");

        assert_eq!(outcome.team, TeamName::from_validated(TEST_TEAM));
        assert_eq!(outcome.agent, AgentName::from_validated("recipient"));
        assert_eq!(outcome.count, 0);
    }

    #[test]
    fn list_mail_rejects_explicit_targets_missing_from_atm_roster() {
        let tempdir = tempdir().expect("tempdir");
        let runtime = ListRuntime {
            roster_present: false,
            metadata_rows: TestMetadataRows::Static(Vec::new()),
            message_records: HashMap::new(),
            load_message_record_count: Arc::new(AtomicUsize::new(0)),
            metadata_query_limits: Arc::new(Mutex::new(Vec::new())),
        };

        let error = list_mail_with_runtime_impl(
            list_query(tempdir.path().to_path_buf(), tempdir.path().to_path_buf()),
            &NullObservability,
            &runtime,
        )
        .expect_err("missing ATM roster member should fail");

        assert!(
            error.code() == crate::error_codes::AtmErrorCode::AgentNotFound,
            "{error:?}"
        );
    }

    #[test]
    fn list_mail_counts_a_500k_mailbox_correctly_without_backend_aggregate() {
        let tempdir = tempdir().expect("tempdir");
        let query_limits = Arc::new(Mutex::new(Vec::new()));
        let runtime = ListRuntime {
            roster_present: true,
            metadata_rows: TestMetadataRows::Generated(LARGE_MAILBOX_ROW_COUNT),
            message_records: HashMap::new(),
            load_message_record_count: Arc::new(AtomicUsize::new(0)),
            metadata_query_limits: query_limits.clone(),
        };
        let target = format!("recipient@{TEST_TEAM}");
        let query = ListQuery::new(
            tempdir.path().to_path_buf(),
            tempdir.path().to_path_buf(),
            TEST_SENDER.parse().expect("caller"),
            Some(&target),
            TEST_TEAM.parse().expect("team"),
            ReadSelection::PendingAck,
            false,
            Some(1),
            None,
            None,
            None,
            None,
        )
        .expect("list query");

        let outcome = list_mail_with_runtime_impl(query, &NullObservability, &runtime)
            .expect("large fallback list outcome");

        assert_eq!(outcome.count, 1);
        assert_eq!(outcome.bucket_counts.unread, LARGE_MAILBOX_ROW_COUNT - 4);
        assert_eq!(outcome.bucket_counts.pending_ack, 2);
        assert_eq!(outcome.bucket_counts.history, 2);
        assert!(outcome.history_collapsed);
        assert_eq!(
            query_limits
                .lock()
                .expect("metadata query limits lock")
                .as_slice(),
            &[None],
            "the no-aggregate fallback must read full metadata before counting"
        );
    }

    #[test]
    fn metadata_backed_contains_fetches_durable_body_only_for_surviving_summary_miss_rows() {
        let tempdir = tempdir().expect("tempdir");
        let team_dir = tempdir.path().join(".claude").join("teams").join(TEST_TEAM);
        std::fs::create_dir_all(&team_dir).expect("team dir");
        let (summary_row, summary_message) = metadata_row(
            "durable body with needle",
            Some("summary needle"),
            TEST_SENDER,
        );
        let (body_row, body_message) = metadata_row(
            "durable body with needle",
            Some("summary miss"),
            TEST_SENDER,
        );
        let (rejected_row, rejected_message) = metadata_row(
            "durable body with needle",
            Some("summary miss"),
            "other-sender",
        );
        let (runtime, load_count) = runtime_with_messages(
            &tempdir,
            vec![
                (summary_row, summary_message),
                (body_row, body_message),
                (rejected_row, rejected_message),
            ],
            true,
        );
        let outcome = list_mail_with_runtime_impl(
            ListQuery::new(
                tempdir.path().to_path_buf(),
                tempdir.path().to_path_buf(),
                TEST_SENDER.parse().expect("caller"),
                Some(&format!("recipient@{TEST_TEAM}")),
                TEST_TEAM.parse().expect("team"),
                ReadSelection::All,
                false,
                None,
                Some(TEST_SENDER),
                None,
                None,
                Some("needle"),
            )
            .expect("list query"),
            &NullObservability,
            &runtime,
        )
        .expect("list outcome");

        assert_eq!(outcome.count, 2);
        assert_eq!(load_count.load(Ordering::SeqCst), 1);
    }
}
