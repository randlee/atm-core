//! Backend-neutral typed message-search capability.
//!
//! This module intentionally contains no FTS syntax, SQL, renderer handle, or
//! HTTP DTO.  The concrete storage adapter owns compilation into its local
//! search engine; callers can only construct validated data values.

use sc_error::Error;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::contract::{MessageKey, sealed};

use crate::schema::AtmMessageId;
use crate::template_workflow::{
    EffectiveTag, MessageTagProvenance, WorkflowIteration, WorkflowScopeId, WorkflowScopeKind,
    WorkflowSnapshot, WorkflowStage, WorkflowState, WorkflowTransition,
};
use crate::types::{AgentName, ChatId, IsoTimestamp, TaskId, TeamName, TemplateSha};

mod mailbox_filters;
pub use mailbox_filters::{
    SearchAckState, SearchCount, SearchCountGroupBy, SearchCountKey, SearchMailboxSelection,
    SearchReadState,
};

/// One bounded literal term in a typed search expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchAtom {
    Term(String),
    Phrase(String),
}

impl SearchAtom {
    pub fn term(value: impl Into<String>) -> Result<Self, Error> {
        Self::validated(value.into()).map(Self::Term)
    }

    pub fn phrase(value: impl Into<String>) -> Result<Self, Error> {
        Self::validated(value.into()).map(Self::Phrase)
    }

    fn validated(value: String) -> Result<String, Error> {
        if value.is_empty() || value.len() > 256 {
            return Err(atm_error::atm_message_validation_failed_default(
                "search atoms must contain 1 through 256 UTF-8 bytes",
            ));
        }
        Ok(value)
    }

    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Term(value) | Self::Phrase(value) => value,
        }
    }
}

/// A bounded expression tree.  Call [`SearchExpression::validate`] at the
/// storage boundary so manually assembled public DTOs cannot bypass limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchExpression {
    Atom(SearchAtom),
    All(Vec<SearchExpression>),
    Any(Vec<SearchExpression>),
    Not(Box<SearchExpression>),
    Near {
        terms: Vec<SearchAtom>,
        max_distance: u8,
    },
}

impl SearchExpression {
    pub fn validate(&self) -> Result<(), Error> {
        let mut nodes = 0_usize;
        self.validate_inner(1, &mut nodes, false)
    }

    fn validate_inner(
        &self,
        depth: usize,
        nodes: &mut usize,
        inside_all_with_positive_sibling: bool,
    ) -> Result<(), Error> {
        if depth > 8 {
            return Err(atm_error::atm_message_validation_failed_default(
                "search expression exceeds depth limit of 8",
            ));
        }
        *nodes += 1;
        if *nodes > 64 {
            return Err(atm_error::atm_message_validation_failed_default(
                "search expression exceeds node limit of 64",
            ));
        }
        match self {
            Self::Atom(atom) => {
                let _ = SearchAtom::validated(atom.text().to_owned())?;
            }
            Self::All(children) => {
                if children.is_empty() {
                    return Err(atm_error::atm_message_validation_failed_default(
                        "search All group must not be empty",
                    ));
                }
                let positives = children
                    .iter()
                    .filter(|child| !matches!(child, Self::Not(_)))
                    .count();
                for child in children {
                    child.validate_inner(depth + 1, nodes, positives > 0)?;
                }
            }
            Self::Any(children) => {
                if children.is_empty() {
                    return Err(atm_error::atm_message_validation_failed_default(
                        "search Any group must not be empty",
                    ));
                }
                for child in children {
                    if matches!(child, Self::Not(_)) {
                        return Err(atm_error::atm_message_validation_failed_default(
                            "search Any group cannot contain Not",
                        ));
                    }
                    child.validate_inner(depth + 1, nodes, false)?;
                }
            }
            Self::Not(child) => {
                if !inside_all_with_positive_sibling {
                    return Err(atm_error::atm_message_validation_failed_default(
                        "search Not is valid only inside All with a positive sibling",
                    ));
                }
                child.validate_inner(depth + 1, nodes, false)?;
            }
            Self::Near {
                terms,
                max_distance,
            } => {
                if !(2..=8).contains(&terms.len()) {
                    return Err(atm_error::atm_message_validation_failed_default(
                        "search Near requires 2 through 8 atoms",
                    ));
                }
                if !(1..=16).contains(max_distance) {
                    return Err(atm_error::atm_message_validation_failed_default(
                        "search Near distance must be in the inclusive range 1..=16",
                    ));
                }
                for atom in terms {
                    let _ = SearchAtom::validated(atom.text().to_owned())?;
                }
            }
        }
        Ok(())
    }
}

/// Validated JSON-object key used in template metadata and variable filters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct SearchKey(String);

impl SearchKey {
    pub fn new(value: impl Into<String>) -> Result<Self, Error> {
        let value = value.into();
        let bytes = value.as_bytes();
        let valid = (1..=64).contains(&bytes.len())
            && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
            && bytes[1..]
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        if !valid {
            return Err(atm_error::atm_message_validation_failed_default(
                "search key must match ASCII ^[A-Za-z_][A-Za-z0-9_-]{0,63}$",
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SearchKey {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for SearchKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(|error| serde::de::Error::custom(atm_error::render(&error)))
    }
}

/// Bounded data value. It is never interpreted as SQL or FTS syntax.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SearchValue(String);

impl SearchValue {
    pub fn new(value: impl Into<String>) -> Result<Self, Error> {
        let value = value.into();
        if value.len() > 4096 {
            return Err(atm_error::atm_message_validation_failed_default(
                "search value exceeds the 4 KiB limit",
            ));
        }
        Ok(Self(value))
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SearchValue {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for SearchValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?)
            .map_err(|error| serde::de::Error::custom(atm_error::render(&error)))
    }
}

/// One parameterized metadata-match mode exposed by the public query API.
///
/// Prefix semantics are intentionally limited to template metadata. Variable
/// filters stay exact, which prevents a convenience wildcard from becoming a
/// second query language over JSON1 paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchMetadataMatch {
    Exact(SearchValue),
    Prefix(SearchValue),
}

impl SearchMetadataMatch {
    pub fn exact(value: impl Into<String>) -> Result<Self, Error> {
        Ok(Self::Exact(SearchValue::new(value)?))
    }

    pub fn prefix(value: impl Into<String>) -> Result<Self, Error> {
        let value = SearchValue::new(value)?;
        if value.as_str().is_empty() {
            return Err(atm_error::atm_message_validation_failed_default(
                "search metadata prefix must not be empty",
            ));
        }
        Ok(Self::Prefix(value))
    }

    #[must_use]
    pub fn value(&self) -> &SearchValue {
        match self {
            Self::Exact(value) | Self::Prefix(value) => value,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SearchLimit(u32);

impl SearchLimit {
    pub const DEFAULT: Self = Self(50);
    pub fn new(value: u32) -> Result<Self, Error> {
        if !(1..=200).contains(&value) {
            return Err(atm_error::atm_message_validation_failed_default(
                "search limit must be in the inclusive range 1..=200",
            ));
        }
        Ok(Self(value))
    }
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl<'de> Deserialize<'de> for SearchLimit {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Self::new(u32::deserialize(deserializer)?)
            .map_err(|error| serde::de::Error::custom(atm_error::render(&error)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SearchCursor(String);

impl SearchCursor {
    pub fn new(value: impl Into<String>) -> Result<Self, Error> {
        let value = value.into();
        if value.is_empty() || value.len() > 2048 {
            return Err(atm_error::atm_message_validation_failed_default(
                "search cursor must contain 1 through 2048 bytes",
            ));
        }
        Ok(Self(value))
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SearchCursor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?)
            .map_err(|error| serde::de::Error::custom(atm_error::render(&error)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPageRequest {
    pub limit: SearchLimit,
    pub cursor: Option<SearchCursor>,
}

impl Default for SearchPageRequest {
    fn default() -> Self {
        Self {
            limit: SearchLimit::DEFAULT,
            cursor: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[rustfmt::skip]
pub struct SearchFilters {
    pub team: Option<TeamName>,
    pub agent: Option<AgentName>,
    pub from_agent: Option<AgentName>,
    pub template_sha: Option<TemplateSha>,
    pub template_metadata: Vec<(SearchKey, SearchMetadataMatch)>,
    pub vars: Vec<(SearchKey, SearchValue)>,
    pub tags: Vec<String>,
    /// Canonical effective-tag search projection. Unlike `tags`, this never
    /// falls back to legacy instance tags when an AN.10 projection is absent.
    pub effective_tags: Vec<EffectiveTag>,
    pub category: Option<String>,
    pub workflow_scope_kind: Option<WorkflowScopeKind>,
    pub workflow_scope_id: Option<WorkflowScopeId>,
    pub workflow_state: Option<WorkflowState>,
    pub workflow_stage: Option<WorkflowStage>,
    pub workflow_transition: Option<WorkflowTransition>,
    pub workflow_iteration: Option<WorkflowIteration>,
    pub time_range: Option<TimeRange>,
    /// Exact durable protocol identifier named by the mailbox command.
    pub message_id: Option<AtmMessageId>, pub task_id: Option<TaskId>, pub contains: Option<String>, pub read_state: Option<SearchReadState>, pub ack_state: Option<SearchAckState>, pub current_only: bool, pub mailbox_selection: Option<SearchMailboxSelection>, }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MailboxBucket {
    Unread,
    PendingAck,
    History,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    pub since: Option<IsoTimestamp>,
    pub until: Option<IsoTimestamp>,
}

impl TimeRange {
    pub fn validate(&self) -> Result<(), Error> {
        if let (Some(since), Some(until)) = (self.since, self.until)
            && since > until
        {
            return Err(atm_error::atm_message_validation_failed_default(
                "search time range since must not be after until",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SimpleAggregate {
    Count,
    GroupBy(SearchGroupBy),
    Min(SearchTimestampField),
    Max(SearchTimestampField),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchGroupBy {
    Field(SearchGroupField),
    Var(SearchKey),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchGroupField {
    Team,
    Agent,
    FromAgent,
    TemplateType,
    Category,
    WorkflowScopeKind,
    WorkflowState,
    WorkflowStage,
    WorkflowTransition,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchTimestampField {
    MessageAt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MessageSearchQuery {
    pub expression: Option<SearchExpression>,
    pub filters: SearchFilters,
    pub aggregate: Option<SimpleAggregate>,
    pub page: SearchPageRequest,
    pub per_mailbox: bool,
}

impl MessageSearchQuery {
    pub fn validate(&self) -> Result<(), Error> {
        if let Some(expression) = &self.expression {
            expression.validate()?;
        }
        if let Some(range) = &self.filters.time_range {
            range.validate()?;
        }
        // These values can enter through the serialized HTTP contract, so
        // validate their public invariants again at the storage boundary.
        let _ = SearchLimit::new(self.page.limit.get())?;
        if let Some(cursor) = &self.page.cursor {
            let _ = SearchCursor::new(cursor.as_str())?;
        }
        if let Some(template_sha) = &self.filters.template_sha {
            let _ = TemplateSha::new(template_sha.as_str())?;
        }
        for (key, value) in &self.filters.template_metadata {
            let _ = SearchKey::new(key.as_str())?;
            match value {
                SearchMetadataMatch::Exact(value) => {
                    let _ = SearchValue::new(value.as_str())?;
                }
                SearchMetadataMatch::Prefix(value) => {
                    let _ = SearchMetadataMatch::prefix(value.as_str())?;
                }
            }
        }
        for (key, value) in &self.filters.vars {
            let _ = SearchKey::new(key.as_str())?;
            let _ = SearchValue::new(value.as_str())?;
        }
        for tag in &self.filters.tags {
            if tag.len() > 4096 {
                return Err(atm_error::atm_message_validation_failed_default(
                    "search tag exceeds the 4 KiB limit",
                ));
            }
        }
        for tag in &self.filters.effective_tags {
            let _ = EffectiveTag::new(tag.as_str().to_owned())?;
        }
        if let Some(value) = &self.filters.workflow_scope_kind {
            let _ = WorkflowScopeKind::new(value.as_str().to_owned())?;
        }
        if let Some(value) = &self.filters.workflow_scope_id {
            let _ = WorkflowScopeId::new(value.as_str().to_owned())?;
        }
        if let Some(value) = &self.filters.workflow_state {
            let _ = WorkflowState::new(value.as_str().to_owned())?;
        }
        if let Some(value) = &self.filters.workflow_stage {
            let _ = WorkflowStage::new(value.as_str().to_owned())?;
        }
        if let Some(value) = &self.filters.workflow_transition {
            let _ = WorkflowTransition::new(value.as_str().to_owned())?;
        }
        if let Some(value) = &self.filters.workflow_iteration {
            let _ = WorkflowIteration::new(value.as_str().to_owned())?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchDeadline {
    remaining: Duration,
}
impl SearchDeadline {
    pub fn new(remaining: Duration) -> Result<Self, Error> {
        if remaining.is_zero() {
            return Err(atm_error::atm_message_validation_failed_default(
                "search deadline must be non-zero",
            ));
        }
        Ok(Self { remaining })
    }
    #[must_use]
    pub const fn remaining(self) -> Duration {
        self.remaining
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SearchResultKey {
    pub team: TeamName,
    pub agent: AgentName,
    pub message_key: MessageKey,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSearchAddress {
    pub agent: AgentName,
    pub team: TeamName,
    pub chat_id: Option<ChatId>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SearchMatchField {
    BodyText,
    Summary,
    Tag,
    VarValue,
    FromAgent,
    TemplateContent,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSearchMatch {
    pub key: SearchResultKey,
    pub message_id: Option<String>,
    pub message_at: IsoTimestamp,
    pub from: StoredSearchAddress,
    pub to: StoredSearchAddress,
    pub template_sha: Option<TemplateSha>,
    pub template_type: Option<String>,
    pub category: Option<String>,
    pub match_fields: Vec<SearchMatchField>,
    /// Backend-produced context for indexed text. Filter-only matches leave
    /// this absent, so callers can render honest metadata-only results.
    pub snippet: Option<String>,
    /// Immutable AN.10 workflow snapshot and explicit tag provenance. `None`
    /// means the record was not admitted under that contract; consumers must
    /// not synthesize it from legacy `tags_json`.
    pub workflow: Option<StoredWorkflowMetadata>,
}

/// The workflow facts available to local query and telemetry projections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredWorkflowMetadata {
    pub snapshot: WorkflowSnapshot,
    pub tag_provenance: MessageTagProvenance,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchGroup {
    pub key: String,
    pub count: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchAggregate {
    Count {
        value: u64,
    },
    Groups {
        by: SearchGroupBy,
        groups: Vec<SearchGroup>,
    },
    Timestamp {
        field: SearchTimestampField,
        value: Option<IsoTimestamp>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSearchPage {
    pub matches: Vec<StoredSearchMatch>,
    pub aggregate: Option<SearchAggregate>,
    pub next_cursor: Option<SearchCursor>,
}

/// Fixed, backend-controlled search capability. `atm-storage-rusqlite` owns
/// the production FTS implementation; test contracts use the allowlisted fake.
pub trait MessageSearchStore: sealed::Sealed + Send + Sync {
    fn search(&self, query: &MessageSearchQuery) -> Result<MessageSearchPage, Error>;
}

/// Tokio-safe companion for the same semantic capability.
#[async_trait::async_trait]
pub trait AsyncMessageSearchStore: MessageSearchStore {
    async fn search_async(
        &self,
        query: MessageSearchQuery,
        deadline: SearchDeadline,
    ) -> Result<MessageSearchPage, Error>;
}

#[cfg(any(test, feature = "test-utils"))]
#[path = "testing/search.rs"]
mod in_memory;
#[cfg(any(test, feature = "test-utils"))]
pub use in_memory::{InMemoryMessageSearchStore, InMemorySearchDocument};

impl fmt::Display for SearchKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn fixture(key: &str) -> StoredSearchMatch {
        let team: TeamName = "test-team".parse().expect("team");
        let agent: AgentName = "test-agent".parse().expect("agent");
        StoredSearchMatch {
            key: SearchResultKey {
                team: team.clone(),
                agent: agent.clone(),
                message_key: MessageKey::new(key).expect("key"),
            },
            message_id: None,
            message_at: IsoTimestamp::from_datetime(Utc::now()),
            from: StoredSearchAddress {
                agent: agent.clone(),
                team: team.clone(),
                chat_id: None,
            },
            to: StoredSearchAddress {
                agent,
                team,
                chat_id: None,
            },
            template_sha: None,
            template_type: None,
            category: Some("assignment".to_owned()),
            match_fields: vec![SearchMatchField::BodyText],
            snippet: None,
            workflow: None,
        }
    }

    #[test]
    fn validation_rejects_all_known_untrusted_search_shapes() {
        for invalid in ["", "0bad", "a.b", "a[b]", "a/b", &"x".repeat(65)] {
            assert!(SearchKey::new(invalid).is_err(), "{invalid:?} must reject");
        }
        assert!(SearchValue::new("x".repeat(4097)).is_err());
        assert!(SearchLimit::new(0).is_err());
        assert!(SearchLimit::new(201).is_err());
        assert!(
            SearchExpression::Not(Box::new(SearchExpression::Atom(
                SearchAtom::term("x").expect("atom")
            )))
            .validate()
            .is_err()
        );
        assert!(
            SearchExpression::Any(vec![SearchExpression::Not(Box::new(
                SearchExpression::Atom(SearchAtom::term("x").expect("atom"))
            ))])
            .validate()
            .is_err()
        );
        assert!(
            SearchExpression::Near {
                terms: vec![SearchAtom::term("x").expect("atom")],
                max_distance: 1
            }
            .validate()
            .is_err()
        );
        assert!(SearchAtom::phrase("x".repeat(257)).is_err());
        assert!(
            SearchExpression::All(vec![SearchExpression::Not(Box::new(
                SearchExpression::Atom(SearchAtom::term("x").expect("atom")),
            ))])
            .validate()
            .is_err()
        );
        let mut depth = SearchExpression::Atom(SearchAtom::term("x").expect("atom"));
        for _ in 0..8 {
            depth = SearchExpression::All(vec![depth]);
        }
        assert!(depth.validate().is_err());
        assert!(
            SearchExpression::Any(
                (0..65)
                    .map(|_| SearchExpression::Atom(SearchAtom::term("x").expect("atom")))
                    .collect(),
            )
            .validate()
            .is_err()
        );
    }

    #[test]
    fn in_memory_contract_honors_filters_sort_and_count_aggregate() {
        let store = InMemoryMessageSearchStore::default();
        store.insert_for_test(fixture("atm:one"));
        store.insert_for_test(fixture("atm:two"));
        let query = MessageSearchQuery {
            aggregate: Some(SimpleAggregate::Count),
            ..MessageSearchQuery::default()
        };
        let page = store.search(&query).expect("fake search");
        assert_eq!(page.matches.len(), 2);
        assert_eq!(page.aggregate, Some(SearchAggregate::Count { value: 2 }));
    }

    #[test]
    fn in_memory_contract_applies_typed_expression_structured_filters_and_var_grouping() {
        let store = InMemoryMessageSearchStore::default();
        let mut accepted = InMemorySearchDocument::from(fixture("atm:accepted"));
        accepted.body_text = "urgent release task".to_owned();
        accepted.tags = vec!["phase-an".to_owned()];
        accepted.vars.insert(
            SearchKey::new("sprint").expect("key"),
            SearchValue::new("AN.5").expect("value"),
        );
        accepted.template_metadata.insert(
            SearchKey::new("kind").expect("key"),
            SearchValue::new("assignment").expect("value"),
        );
        store.insert_document_for_test(accepted);

        let mut excluded = InMemorySearchDocument::from(fixture("atm:excluded"));
        excluded.body_text = "urgent old task".to_owned();
        excluded.tags = vec!["phase-an".to_owned()];
        excluded.vars.insert(
            SearchKey::new("sprint").expect("key"),
            SearchValue::new("AN.5").expect("value"),
        );
        excluded.template_metadata.insert(
            SearchKey::new("kind").expect("key"),
            SearchValue::new("assignment").expect("value"),
        );
        store.insert_document_for_test(excluded);

        let sprint = SearchKey::new("sprint").expect("key");
        let query = MessageSearchQuery {
            expression: Some(SearchExpression::All(vec![
                SearchExpression::Atom(SearchAtom::term("urgent").expect("atom")),
                SearchExpression::Not(Box::new(SearchExpression::Atom(
                    SearchAtom::term("old").expect("atom"),
                ))),
            ])),
            filters: SearchFilters {
                tags: vec!["phase-an".to_owned()],
                vars: vec![(sprint.clone(), SearchValue::new("AN.5").expect("value"))],
                template_metadata: vec![(
                    SearchKey::new("kind").expect("key"),
                    SearchMetadataMatch::exact("assignment").expect("value"),
                )],
                ..SearchFilters::default()
            },
            aggregate: Some(SimpleAggregate::GroupBy(SearchGroupBy::Var(sprint))),
            ..MessageSearchQuery::default()
        };
        let page = store.search(&query).expect("fake search");
        assert_eq!(page.matches.len(), 1);
        assert_eq!(page.matches[0].key.message_key.as_str(), "atm:accepted");
        assert_eq!(
            page.matches[0].match_fields,
            vec![SearchMatchField::BodyText]
        );
        assert_eq!(
            page.aggregate,
            Some(SearchAggregate::Groups {
                by: SearchGroupBy::Var(SearchKey::new("sprint").expect("key")),
                groups: vec![SearchGroup {
                    key: "AN.5".to_owned(),
                    count: 1,
                }],
            })
        );
    }

    #[test]
    fn in_memory_contract_uses_the_frozen_cursor_and_dedup_rules() {
        let store = InMemoryMessageSearchStore::default();
        let timestamp: IsoTimestamp = "2026-08-12T00:00:00Z".parse().expect("timestamp");
        for (key, team, message_id) in [
            ("atm:first", "a-team", Some("same-id")),
            ("atm:duplicate", "b-team", Some("same-id")),
            ("atm:third", "c-team", None),
        ] {
            let mut record = fixture(key);
            record.message_at = timestamp;
            record.key.team = team.parse().expect("team");
            record.to.team = record.key.team.clone();
            record.from.team = record.key.team.clone();
            record.message_id = message_id.map(str::to_owned);
            store.insert_document_for_test(InMemorySearchDocument {
                body_text: "cursor needle".to_owned(),
                ..record.into()
            });
        }

        let mut query = MessageSearchQuery {
            expression: Some(SearchExpression::Atom(
                SearchAtom::term("needle").expect("atom"),
            )),
            page: SearchPageRequest {
                limit: SearchLimit::new(1).expect("limit"),
                cursor: None,
            },
            ..MessageSearchQuery::default()
        };
        let first = store.search(&query).expect("first page");
        assert_eq!(first.matches[0].key.team.as_str(), "a-team");
        query.page.cursor = first.next_cursor;
        let second = store.search(&query).expect("second page");
        assert_eq!(second.matches[0].key.team.as_str(), "c-team");
        assert!(second.next_cursor.is_none());

        query.per_mailbox = true;
        query.page.cursor = None;
        let first_mailbox = store.search(&query).expect("first mailbox page");
        query.page.cursor = first_mailbox.next_cursor;
        let second_mailbox = store.search(&query).expect("second mailbox page");
        assert_eq!(second_mailbox.matches[0].key.team.as_str(), "b-team");
    }
}
