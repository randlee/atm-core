//! Transport-neutral search application contract and public query grammar.
//!
//! Parsing belongs here so every client-facing surface produces the same
//! bounded `atm-storage` AST.  SQLite/FTS syntax intentionally never crosses
//! this boundary.

use std::str::FromStr;

use atm_storage::{
    AgentName, AsyncMessageSearchStore, IsoTimestamp, MessageSearchPage, MessageSearchQuery,
    SearchAggregate, SearchAtom, SearchCursor, SearchDeadline, SearchExpression, SearchFilters,
    SearchGroupBy, SearchKey, SearchLimit, SearchMetadataMatch, SearchPageRequest, SearchResultKey,
    SearchTimestampField, SearchValue, SimpleAggregate, StoredSearchAddress, StoredSearchMatch,
    TeamName, TemplateSha, TimeRange,
};
use sc_error::Error;
use serde::{Deserialize, Serialize};

use crate::api::{AuthenticatedIngress, RequestDeadline};
use crate::workflow_analytics::{
    LifecycleObservation, WorkflowProjectionRequest, project_lifecycles,
};

/// Core-owned request shared by CLI and HTTP adapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRequest {
    /// Transport-neutral public input.  It is compiled exactly once by core,
    /// so CLI and direct HTTP callers share the same bounded grammar rather
    /// than HTTP accepting a second, serialized storage language.
    pub query: SearchInput,
    /// Optional generic lifecycle projection over the bounded local result
    /// set. The request remains unavailable to peer ingress.
    #[serde(default)]
    pub lifecycle: Option<WorkflowProjectionRequest>,
}

/// Core-owned result shared by CLI and HTTP adapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub hits: Vec<SearchHit>,
    pub aggregate: Option<SearchAggregate>,
    pub next_cursor: Option<SearchCursor>,
    /// Deterministic one-to-one lifecycle observations when requested.
    #[serde(default)]
    pub lifecycle: Option<Vec<LifecycleObservation>>,
}

/// A rendered projection of one storage match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub key: SearchResultKey,
    pub message_id: Option<String>,
    pub message_at: IsoTimestamp,
    /// Sender identity, including team and optional chat identity.
    pub from_agent: StoredSearchAddress,
    /// Recipient mailbox identity, including team and optional chat identity.
    pub to_agent: StoredSearchAddress,
    pub template_type: Option<String>,
    pub category: Option<String>,
    pub snippet: String,
    /// Immutable workflow snapshot and each explicit provenance set. Legacy
    /// rows deliberately leave this absent rather than pretending their
    /// instance tags are an effective workflow projection.
    pub workflow: Option<atm_storage::StoredWorkflowMetadata>,
}

/// Public primitive values decoded by either the CLI or HTTP adapter.
///
/// This deliberately has no clap, HTTP, SQLite, or FTS dependency. The two
/// outer adapters construct it and call [`SearchInput::compile`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchInput {
    pub text: Option<String>,
    pub raw_match: bool,
    pub template_meta: Vec<String>,
    pub vars: Vec<String>,
    pub tags: Vec<String>,
    pub effective_tags: Vec<String>,
    pub category: Option<String>,
    pub workflow_scope_kind: Option<String>,
    pub workflow_scope_id: Option<String>,
    pub workflow_state: Option<String>,
    pub workflow_stage: Option<String>,
    pub workflow_transition: Option<String>,
    pub workflow_iteration: Option<String>,
    pub from: Option<String>,
    pub team: Option<String>,
    pub agent: Option<String>,
    pub template_sha: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub per_mailbox: bool,
    pub aggregate: Option<SearchAggregateInput>,
}

/// One deliberately small aggregation selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchAggregateInput {
    Count,
    GroupBy(String),
    MinMessageAt,
    MaxMessageAt,
}

impl SearchInput {
    /// Compiles public primitives to AN.5's backend-neutral storage DTO.
    pub fn compile_query(&self) -> Result<MessageSearchQuery, Error> {
        let query = MessageSearchQuery {
            expression: self.parse_expression()?,
            filters: self.compile_filters()?,
            aggregate: self.parse_aggregate()?,
            page: self.parse_page()?,
            per_mailbox: self.per_mailbox,
        };
        query.validate()?;
        Ok(query)
    }

    fn compile_filters(&self) -> Result<SearchFilters, Error> {
        Ok(SearchFilters {
            team: self.parse_team()?,
            agent: self.parse_agent()?,
            from_agent: self.parse_from_agent()?,
            template_sha: self.parse_template_sha()?,
            template_metadata: self.parse_template_metadata()?,
            vars: self.parse_vars()?,
            tags: self.tags.clone(),
            effective_tags: self.parse_effective_tags()?,
            category: self.category.clone(),
            workflow_scope_kind: self.parse_workflow_scope_kind()?,
            workflow_scope_id: self.parse_workflow_scope_id()?,
            workflow_state: self.parse_workflow_state()?,
            workflow_stage: self.parse_workflow_stage()?,
            workflow_transition: self.parse_workflow_transition()?,
            workflow_iteration: self.parse_workflow_iteration()?,
            time_range: self.parse_time_range()?,
            message_id: None,
            task_id: None,
            contains: None,
            read_state: None,
            ack_state: None,
            current_only: false,
            mailbox_selection: None,
        })
    }

    fn parse_expression(&self) -> Result<Option<SearchExpression>, Error> {
        self.text
            .as_deref()
            .map(|value| parse_search_expression(value, self.raw_match))
            .transpose()
    }

    fn parse_team(&self) -> Result<Option<TeamName>, Error> {
        self.team.as_deref().map(TeamName::from_str).transpose()
    }

    fn parse_agent(&self) -> Result<Option<AgentName>, Error> {
        self.agent.as_deref().map(AgentName::from_str).transpose()
    }

    fn parse_from_agent(&self) -> Result<Option<AgentName>, Error> {
        self.from.as_deref().map(AgentName::from_str).transpose()
    }

    fn parse_template_sha(&self) -> Result<Option<TemplateSha>, Error> {
        self.template_sha
            .as_deref()
            .map(TemplateSha::from_str)
            .transpose()
    }

    fn parse_template_metadata(&self) -> Result<Vec<(SearchKey, SearchMetadataMatch)>, Error> {
        self.template_meta
            .iter()
            .map(|value| parse_metadata_match(value))
            .collect()
    }

    fn parse_vars(&self) -> Result<Vec<(SearchKey, SearchValue)>, Error> {
        self.vars
            .iter()
            .map(|value| parse_key_value(value, "variable"))
            .collect()
    }

    fn parse_effective_tags(&self) -> Result<Vec<atm_storage::EffectiveTag>, Error> {
        self.effective_tags
            .iter()
            .cloned()
            .map(atm_storage::EffectiveTag::new)
            .collect()
    }

    fn parse_workflow_scope_kind(&self) -> Result<Option<atm_storage::WorkflowScopeKind>, Error> {
        self.workflow_scope_kind
            .as_deref()
            .map(atm_storage::WorkflowScopeKind::new)
            .transpose()
    }

    fn parse_workflow_scope_id(&self) -> Result<Option<atm_storage::WorkflowScopeId>, Error> {
        self.workflow_scope_id
            .as_deref()
            .map(atm_storage::WorkflowScopeId::new)
            .transpose()
    }

    fn parse_workflow_state(&self) -> Result<Option<atm_storage::WorkflowState>, Error> {
        self.workflow_state
            .as_deref()
            .map(atm_storage::WorkflowState::new)
            .transpose()
    }

    fn parse_workflow_stage(&self) -> Result<Option<atm_storage::WorkflowStage>, Error> {
        self.workflow_stage
            .as_deref()
            .map(atm_storage::WorkflowStage::new)
            .transpose()
    }

    fn parse_workflow_transition(&self) -> Result<Option<atm_storage::WorkflowTransition>, Error> {
        self.workflow_transition
            .as_deref()
            .map(atm_storage::WorkflowTransition::new)
            .transpose()
    }

    fn parse_workflow_iteration(&self) -> Result<Option<atm_storage::WorkflowIteration>, Error> {
        self.workflow_iteration
            .as_deref()
            .map(atm_storage::WorkflowIteration::new)
            .transpose()
    }

    fn parse_time_range(&self) -> Result<Option<TimeRange>, Error> {
        match (&self.since, &self.until) {
            (None, None) => Ok(None),
            (since, until) => Ok(Some(TimeRange {
                since: parse_timestamp(since.as_deref(), "--since")?,
                until: parse_timestamp(until.as_deref(), "--until")?,
            })),
        }
    }

    fn parse_aggregate(&self) -> Result<Option<SimpleAggregate>, Error> {
        self.aggregate
            .as_ref()
            .map(SearchAggregateInput::compile)
            .transpose()
    }

    fn parse_page(&self) -> Result<SearchPageRequest, Error> {
        Ok(SearchPageRequest {
            limit: self
                .limit
                .map(SearchLimit::new)
                .transpose()?
                .unwrap_or(SearchLimit::DEFAULT),
            cursor: self.cursor.clone().map(SearchCursor::new).transpose()?,
        })
    }
}

impl From<SearchInput> for SearchRequest {
    fn from(query: SearchInput) -> Self {
        Self {
            query,
            lifecycle: None,
        }
    }
}

impl SearchRequest {
    /// Compiles the shared public input immediately before storage selection.
    pub fn compile_query(&self) -> Result<MessageSearchQuery, Error> {
        self.query.compile_query()
    }
}

impl SearchAggregateInput {
    fn compile(&self) -> Result<SimpleAggregate, Error> {
        match self {
            Self::Count => Ok(SimpleAggregate::Count),
            Self::GroupBy(value) => {
                let by = parse_group_by(value)?;
                Ok(SimpleAggregate::GroupBy(by))
            }
            Self::MinMessageAt => Ok(SimpleAggregate::Min(SearchTimestampField::MessageAt)),
            Self::MaxMessageAt => Ok(SimpleAggregate::Max(SearchTimestampField::MessageAt)),
        }
    }
}

/// Executes a local-only query through the Tokio-safe storage capability.
pub async fn execute_search(
    ingress: AuthenticatedIngress,
    request: SearchRequest,
    store: &(dyn AsyncMessageSearchStore + Send + Sync),
    deadline: RequestDeadline,
) -> Result<SearchResponse, Error> {
    if ingress != AuthenticatedIngress::Local {
        return Err(atm_error::atm_search_local_only());
    }
    let query = request.compile_query()?;
    let remaining = deadline.remaining().ok_or_else(|| {
        atm_error::atm_daemon_unavailable_default(
            "request deadline expired before local search execution",
        )
    })?;
    let page = store
        .search_async(query, SearchDeadline::new(remaining)?)
        .await?;
    response_from_page(page, request.lifecycle)
}

/// Converts a storage result to the stable public hit projection.
pub fn response_from_page(
    page: MessageSearchPage,
    lifecycle_request: Option<WorkflowProjectionRequest>,
) -> Result<SearchResponse, Error> {
    let lifecycle = lifecycle_request
        .as_ref()
        .map(|request| project_lifecycles(request, page.matches.clone()))
        .transpose()?;
    Ok(SearchResponse {
        hits: page.matches.into_iter().map(hit_from_match).collect(),
        aggregate: page.aggregate,
        next_cursor: page.next_cursor,
        lifecycle,
    })
}

fn hit_from_match(record: StoredSearchMatch) -> SearchHit {
    let snippet = record.snippet.unwrap_or_else(|| {
        if record.match_fields.is_empty() {
            "metadata match".to_owned()
        } else {
            record
                .match_fields
                .iter()
                .map(|field| format!("{field:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    });
    SearchHit {
        key: record.key,
        message_id: record.message_id,
        message_at: record.message_at,
        from_agent: record.from,
        to_agent: record.to,
        template_type: record.template_type,
        category: record.category,
        snippet,
        workflow: record.workflow,
    }
}

fn parse_key_value(
    value: &str,
    label: &str,
) -> Result<(atm_storage::SearchKey, SearchValue), Error> {
    let (key, value) = value.split_once('=').ok_or_else(|| {
        atm_error::atm_message_validation_failed_default(format!(
            "{label} filter must use KEY=VALUE"
        ))
    })?;
    Ok((key.parse()?, SearchValue::new(value)?))
}

fn parse_metadata_match(
    value: &str,
) -> Result<(atm_storage::SearchKey, SearchMetadataMatch), Error> {
    let (key, value) = value.split_once('=').ok_or_else(|| {
        atm_error::atm_message_validation_failed_default(
            "template metadata filter must use KEY=VALUE",
        )
    })?;
    let matcher = if let Some(prefix) = value.strip_suffix('*') {
        SearchMetadataMatch::prefix(prefix)?
    } else {
        SearchMetadataMatch::exact(value)?
    };
    Ok((key.parse()?, matcher))
}

fn parse_timestamp(value: Option<&str>, flag: &str) -> Result<Option<IsoTimestamp>, Error> {
    value
        .map(IsoTimestamp::from_str)
        .transpose()
        .map_err(|error| {
            atm_error::atm_message_validation_failed_default(format!(
                "search {flag} must be RFC 3339: {error}"
            ))
        })
}

/// Parses an ordinary literal phrase or the documented bounded advanced
/// grammar. The advanced grammar intentionally stays tiny: quoted phrases,
/// words, `NEAR(term term[, distance])`, and `AND`/`OR`/`NOT` are converted
/// to the storage AST; arbitrary FTS5 syntax is never accepted.
pub fn parse_search_expression(value: &str, raw_match: bool) -> Result<SearchExpression, Error> {
    if !raw_match {
        return SearchAtom::phrase(value.to_owned()).map(SearchExpression::Atom);
    }
    let tokens = tokenize_advanced(value)?;
    if tokens.is_empty() {
        return Err(atm_error::atm_message_validation_failed_default(
            "--raw-match expression must not be blank",
        ));
    }
    parse_or(&tokens)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Phrase(String),
    Near(Vec<SearchAtom>, u8),
    And,
    Or,
    Not,
}

fn tokenize_advanced(input: &str) -> Result<Vec<Token>, Error> {
    let mut output = Vec::new();
    let characters = input.chars().collect::<Vec<_>>();
    let mut index = 0;
    while let Some(&character) = characters.get(index) {
        if character.is_whitespace() {
            index += 1;
            continue;
        }
        if characters[index..].starts_with(&['N', 'E', 'A', 'R', '(']) {
            let close = characters[index + 5..]
                .iter()
                .position(|character| *character == ')')
                .map(|offset| index + 5 + offset)
                .ok_or_else(|| {
                    atm_error::atm_message_validation_failed_default(
                        "NEAR must use NEAR(term term[, distance])",
                    )
                })?;
            let near = characters[index..=close].iter().collect::<String>();
            output.push(parse_near(&near)?);
            index = close + 1;
            continue;
        }
        if character == '"' {
            index += 1;
            let mut phrase = String::new();
            let mut closed = false;
            while let Some(&character) = characters.get(index) {
                index += 1;
                if character == '"' {
                    closed = true;
                    break;
                }
                phrase.push(character);
            }
            if !closed {
                return Err(atm_error::atm_message_validation_failed_default(
                    "unterminated quoted phrase in --raw-match",
                ));
            }
            output.push(Token::Phrase(phrase));
            continue;
        }
        if !character.is_ascii_alphanumeric() && !matches!(character, '_' | '-') {
            return Err(atm_error::atm_message_validation_failed_default(
                "unsupported --raw-match syntax; use words, quoted phrases, NEAR(...), AND, OR, and NOT",
            ));
        }
        let mut word = String::new();
        while let Some(&character) = characters.get(index) {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                word.push(character);
                index += 1;
            } else {
                break;
            }
        }
        output.push(match word.as_str() {
            "AND" => Token::And,
            "OR" => Token::Or,
            "NOT" => Token::Not,
            _ => Token::Word(word),
        });
    }
    Ok(output)
}

fn parse_near(input: &str) -> Result<Token, Error> {
    let inner = input
        .strip_prefix("NEAR(")
        .and_then(|value| value.strip_suffix(')'))
        .ok_or_else(|| {
            atm_error::atm_message_validation_failed_default(
                "NEAR must use NEAR(term term[, distance])",
            )
        })?;
    let (terms, distance) = match inner.rsplit_once(',') {
        Some((terms, distance)) => (
            terms,
            distance.trim().parse::<u8>().map_err(|_| {
                atm_error::atm_message_validation_failed_default(
                    "NEAR distance must be an integer in the inclusive range 1..=16",
                )
            })?,
        ),
        None => (inner, 10),
    };
    let terms = terms
        .split_whitespace()
        .map(|term| {
            if term.is_empty()
                || !term
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            {
                return Err(atm_error::atm_message_validation_failed_default(
                    "NEAR terms must be plain words; quote/proximity nesting is not supported",
                ));
            }
            SearchAtom::term(term)
        })
        .collect::<Result<Vec<_>, _>>()?;
    SearchExpression::Near {
        terms: terms.clone(),
        max_distance: distance,
    }
    .validate()?;
    Ok(Token::Near(terms, distance))
}

fn parse_or(tokens: &[Token]) -> Result<SearchExpression, Error> {
    let mut groups = Vec::new();
    let mut start = 0;
    for (index, token) in tokens.iter().enumerate() {
        if *token == Token::Or {
            groups.push(parse_and(&tokens[start..index])?);
            start = index + 1;
        }
    }
    groups.push(parse_and(&tokens[start..])?);
    if groups.len() == 1 {
        Ok(groups.remove(0))
    } else {
        Ok(SearchExpression::Any(groups))
    }
}

fn parse_and(tokens: &[Token]) -> Result<SearchExpression, Error> {
    if tokens.is_empty() {
        return Err(atm_error::atm_message_validation_failed_default(
            "--raw-match cannot have an empty boolean branch",
        ));
    }
    let mut items = Vec::new();
    let mut negate = false;
    let mut needs_term = true;
    for token in tokens {
        match token {
            Token::And => {
                if needs_term {
                    return Err(atm_error::atm_message_validation_failed_default(
                        "AND requires a term on both sides",
                    ));
                }
                needs_term = true;
            }
            Token::Not => {
                if !needs_term || negate {
                    return Err(atm_error::atm_message_validation_failed_default(
                        "NOT must precede one term",
                    ));
                }
                negate = true;
            }
            Token::Or => {
                return Err(atm_error::atm_message_validation_failed_default(
                    "internal advanced-search parser error",
                ));
            }
            Token::Word(value) | Token::Phrase(value) => {
                let atom = match token {
                    Token::Word(_) => SearchAtom::term(value.clone())?,
                    Token::Phrase(_) => SearchAtom::phrase(value.clone())?,
                    _ => unreachable!(),
                };
                let expression = SearchExpression::Atom(atom);
                items.push(if negate {
                    negate = false;
                    SearchExpression::Not(Box::new(expression))
                } else {
                    expression
                });
                needs_term = false;
            }
            Token::Near(terms, max_distance) => {
                let expression = SearchExpression::Near {
                    terms: terms.clone(),
                    max_distance: *max_distance,
                };
                items.push(if negate {
                    negate = false;
                    SearchExpression::Not(Box::new(expression))
                } else {
                    expression
                });
                needs_term = false;
            }
        }
    }
    finish_and(items, needs_term)
}

fn finish_and(
    mut items: Vec<SearchExpression>,
    needs_term: bool,
) -> Result<SearchExpression, Error> {
    if needs_term {
        return Err(atm_error::atm_message_validation_failed_default(
            "--raw-match cannot end with an operator",
        ));
    }
    if items
        .iter()
        .all(|item| matches!(item, SearchExpression::Not(_)))
    {
        return Err(atm_error::atm_message_validation_failed_default(
            "--raw-match requires a positive term",
        ));
    }
    if items.len() == 1 {
        Ok(items.remove(0))
    } else {
        Ok(SearchExpression::All(items))
    }
}

fn parse_group_by(value: &str) -> Result<SearchGroupBy, Error> {
    if let Some(key) = value.strip_prefix("var:") {
        return Ok(SearchGroupBy::Var(key.parse()?));
    }
    let field = match value {
        "team" => atm_storage::SearchGroupField::Team,
        "agent" => atm_storage::SearchGroupField::Agent,
        "from" | "from_agent" => atm_storage::SearchGroupField::FromAgent,
        "template_type" => atm_storage::SearchGroupField::TemplateType,
        "category" => atm_storage::SearchGroupField::Category,
        "scope_kind" => atm_storage::SearchGroupField::WorkflowScopeKind,
        "state" => atm_storage::SearchGroupField::WorkflowState,
        "stage" => atm_storage::SearchGroupField::WorkflowStage,
        "transition" => atm_storage::SearchGroupField::WorkflowTransition,
        _ => {
            return Err(atm_error::atm_message_validation_failed_default(
                "group-by must be var:KEY, team, agent, from_agent, template_type, category, scope_kind, state, stage, or transition",
            ));
        }
    };
    Ok(SearchGroupBy::Field(field))
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use super::{SearchInput, SearchRequest, execute_search, parse_search_expression};
    use atm_storage::{
        AgentName, InMemoryMessageSearchStore, IsoTimestamp, MessageKey, MessageTagProvenance,
        SearchExpression, SearchGroupBy, SearchMetadataMatch, SearchResultKey, SimpleAggregate,
        StoredSearchAddress, StoredSearchMatch, StoredWorkflowMetadata, TeamName, WorkflowScopeId,
        WorkflowScopeKind, WorkflowSnapshot, WorkflowStage, WorkflowState, WorkflowTransition,
    };

    fn complete_immediately<T>(future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let mut context = Context::from_waker(Waker::noop());
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("in-memory search test futures must complete immediately"),
        }
    }

    #[test]
    fn ordinary_text_is_one_literal_phrase_even_when_it_looks_like_fts() {
        let expression = parse_search_expression("title:foo NEAR bar", false).expect("expression");
        assert_eq!(
            expression,
            SearchExpression::Atom(
                atm_storage::SearchAtom::phrase("title:foo NEAR bar").expect("phrase")
            )
        );
    }

    #[test]
    fn raw_grammar_rejects_arbitrary_fts_syntax() {
        assert!(parse_search_expression("title:foo", true).is_err());
        assert!(parse_search_expression("title:foo", true).is_err());
    }

    #[test]
    fn raw_grammar_composes_near_with_boolean_terms() {
        let expression = parse_search_expression("urgent AND NEAR(release candidate, 4)", true)
            .expect("bounded expression");
        assert!(matches!(expression, SearchExpression::All(items) if items.len() == 2));
    }

    #[test]
    fn raw_grammar_applies_not_to_a_near_expression() {
        let expression = parse_search_expression("urgent AND NOT NEAR(release candidate, 4)", true)
            .expect("bounded expression");
        assert!(
            matches!(expression, SearchExpression::All(items) if matches!(items[1], SearchExpression::Not(_)))
        );
    }

    #[test]
    fn input_compiles_shared_key_grammar_and_aggregate() {
        let request = SearchInput {
            vars: vec!["phase=an".to_owned()],
            aggregate: Some(super::SearchAggregateInput::GroupBy(
                "var:sprint".to_owned(),
            )),
            ..SearchInput::default()
        }
        .compile_query()
        .expect("request");
        assert_eq!(request.filters.vars[0].0.as_str(), "phase");
        assert_eq!(
            request.aggregate,
            Some(SimpleAggregate::GroupBy(SearchGroupBy::Var(
                atm_storage::SearchKey::new("sprint").expect("key")
            )))
        );
    }

    #[test]
    fn workflow_filter_and_only_four_workflow_group_keys_compile() {
        let query = SearchInput {
            effective_tags: vec!["workflow-state:opened".to_owned()],
            workflow_scope_kind: Some("sprint".to_owned()),
            workflow_scope_id: Some("an-11".to_owned()),
            workflow_state: Some("opened".to_owned()),
            workflow_stage: Some("dev".to_owned()),
            workflow_transition: Some("start".to_owned()),
            workflow_iteration: Some("2".to_owned()),
            aggregate: Some(super::SearchAggregateInput::GroupBy(
                "transition".to_owned(),
            )),
            ..SearchInput::default()
        }
        .compile_query()
        .expect("workflow query");
        assert_eq!(
            query.filters.workflow_scope_id.expect("scope").as_str(),
            "an-11"
        );
        assert_eq!(
            query.filters.effective_tags[0].as_str(),
            "workflow-state:opened"
        );
        assert!(matches!(
            query.aggregate,
            Some(SimpleAggregate::GroupBy(SearchGroupBy::Field(
                atm_storage::SearchGroupField::WorkflowTransition
            )))
        ));
        assert!(super::parse_group_by("scope_id").is_err());
        assert!(super::parse_group_by("iteration").is_err());
    }

    #[test]
    fn raw_grammar_compiles_only_bounded_near_syntax() {
        assert_eq!(
            parse_search_expression("NEAR(urgent release, 4)", true).expect("near"),
            SearchExpression::Near {
                terms: vec![
                    atm_storage::SearchAtom::term("urgent").expect("term"),
                    atm_storage::SearchAtom::term("release").expect("term"),
                ],
                max_distance: 4,
            }
        );
        assert!(parse_search_expression("NEAR(urgent release) OR task", true).is_ok());
    }

    #[test]
    fn metadata_star_is_a_bounded_prefix_match_not_sql_syntax() {
        let request = SearchInput {
            template_meta: vec!["type=qa-*".to_owned()],
            ..SearchInput::default()
        }
        .compile_query()
        .expect("request");
        assert!(matches!(
            request.filters.template_metadata[0].1,
            SearchMetadataMatch::Prefix(_)
        ));
    }

    #[test]
    fn peer_search_is_rejected_before_the_storage_capability_is_selected() {
        let store = InMemoryMessageSearchStore::default();
        let request = SearchRequest {
            query: SearchInput::default(),
            lifecycle: None,
        };
        let error = complete_immediately(execute_search(
            crate::api::AuthenticatedIngress::Peer,
            request,
            &store,
            crate::api::RequestDeadline::after(Duration::from_secs(1)),
        ))
        .expect_err("peer search must reject");
        assert!(error.is(atm_error::ATM_SEARCH_LOCAL_ONLY));
        assert_eq!(store.search_calls_for_test(), 0);
    }

    #[test]
    fn local_search_uses_the_async_storage_capability() {
        let store = InMemoryMessageSearchStore::default();
        let response = complete_immediately(execute_search(
            crate::api::AuthenticatedIngress::Local,
            SearchRequest {
                query: SearchInput::default(),
                lifecycle: None,
            },
            &store,
            crate::api::RequestDeadline::after(Duration::from_secs(1)),
        ))
        .expect("local search");
        assert!(response.hits.is_empty());
        assert_eq!(store.search_calls_for_test(), 1);
    }

    #[test]
    fn local_search_exposes_requested_lifecycle_projection() {
        let store = InMemoryMessageSearchStore::default();
        let team: TeamName = "workflow-test".parse().expect("team");
        let agent: AgentName = "agent".parse().expect("agent");
        for (key, timestamp, state) in [
            ("1", "2026-08-01T00:00:00Z", "opened"),
            ("2", "2026-08-01T00:01:00Z", "closed"),
        ] {
            store.insert_for_test(StoredSearchMatch {
                key: SearchResultKey {
                    team: team.clone(),
                    agent: agent.clone(),
                    message_key: key.parse::<MessageKey>().expect("message key"),
                },
                message_id: Some(key.to_owned()),
                message_at: timestamp.parse::<IsoTimestamp>().expect("timestamp"),
                from: StoredSearchAddress {
                    team: team.clone(),
                    agent: agent.clone(),
                    chat_id: None,
                },
                to: StoredSearchAddress {
                    team: team.clone(),
                    agent: agent.clone(),
                    chat_id: None,
                },
                template_sha: None,
                template_type: None,
                category: None,
                match_fields: Vec::new(),
                snippet: None,
                workflow: Some(StoredWorkflowMetadata {
                    snapshot: WorkflowSnapshot {
                        scope_kind: WorkflowScopeKind::new("sprint").expect("scope kind"),
                        scope_id: WorkflowScopeId::new("an-11").expect("scope id"),
                        state: WorkflowState::new(state).expect("state"),
                        stage: WorkflowStage::new("dev").expect("stage"),
                        transition: WorkflowTransition::new("event").expect("transition"),
                        iteration: None,
                    },
                    tag_provenance: MessageTagProvenance::default(),
                }),
            });
        }
        let response = complete_immediately(execute_search(
            crate::api::AuthenticatedIngress::Local,
            SearchRequest {
                query: SearchInput::default(),
                lifecycle: Some(crate::WorkflowProjectionRequest {
                    scope_kind: WorkflowScopeKind::new("sprint").expect("scope kind"),
                    scope_id: Some(WorkflowScopeId::new("an-11").expect("scope id")),
                    start: crate::WorkflowSelector {
                        state: Some(WorkflowState::new("opened").expect("state")),
                        ..Default::default()
                    },
                    end: crate::WorkflowSelector {
                        state: Some(WorkflowState::new("closed").expect("state")),
                        ..Default::default()
                    },
                    time_range: None,
                }),
            },
            &store,
            crate::api::RequestDeadline::after(Duration::from_secs(1)),
        ))
        .expect("local lifecycle search");
        assert!(matches!(
            response.lifecycle.as_deref(),
            Some([crate::LifecycleObservation::Completed { .. }])
        ));
    }

    #[test]
    fn serialized_http_input_uses_the_same_bounded_compiler_as_the_cli() {
        let input = SearchInput {
            text: Some("urgent AND NEAR(release candidate, 4)".to_owned()),
            raw_match: true,
            template_meta: vec!["type=qa-*".to_owned()],
            vars: vec!["phase=an".to_owned()],
            aggregate: Some(super::SearchAggregateInput::Count),
            ..SearchInput::default()
        };
        let cli_query = input.compile_query().expect("CLI compiler");
        let http_request: SearchRequest =
            serde_json::from_slice(&serde_json::to_vec(&SearchRequest::from(input)).expect("JSON"))
                .expect("HTTP request JSON");
        assert_eq!(
            http_request.compile_query().expect("HTTP compiler"),
            cli_query
        );
    }
}
