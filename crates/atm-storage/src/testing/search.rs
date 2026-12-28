//! Test-only in-memory search implementation.
#[cfg(any(test, feature = "test-utils"))]
mod implementation {
    use sc_error::Error;

    use super::super::*;
    use std::collections::BTreeMap;

    /// Complete fixture document accepted by the authorized in-memory search fake.
    ///
    /// This keeps the fake on the same typed expression/filter/aggregate contract
    /// as a production adapter without exposing a backend query language.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct InMemorySearchDocument {
        pub stored: StoredSearchMatch,
        pub body_text: String,
        pub summary: String,
        pub tags: Vec<String>,
        pub vars: BTreeMap<SearchKey, SearchValue>,
        pub template_metadata: BTreeMap<SearchKey, SearchValue>,
        pub template_content: String,
    }

    impl From<StoredSearchMatch> for InMemorySearchDocument {
        fn from(stored: StoredSearchMatch) -> Self {
            Self {
                stored,
                body_text: String::new(),
                summary: String::new(),
                tags: Vec::new(),
                vars: BTreeMap::new(),
                template_metadata: BTreeMap::new(),
                template_content: String::new(),
            }
        }
    }

    #[derive(Default)]
    pub struct InMemoryMessageSearchStore {
        records: std::sync::Mutex<Vec<InMemorySearchDocument>>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl InMemoryMessageSearchStore {
        pub fn insert_for_test(&self, record: StoredSearchMatch) {
            self.insert_document_for_test(record.into());
        }

        pub fn insert_document_for_test(&self, document: InMemorySearchDocument) {
            self.records
                .lock()
                .expect("search fake lock")
                .push(document);
        }

        #[doc(hidden)]
        #[must_use]
        pub fn search_calls_for_test(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl sealed::Sealed for InMemoryMessageSearchStore {}

    impl MessageSearchStore for InMemoryMessageSearchStore {
        fn search(&self, query: &MessageSearchQuery) -> Result<MessageSearchPage, Error> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            query.validate()?;
            let cursor = query
                .page
                .cursor
                .as_ref()
                .map(|cursor| decode_fake_cursor(cursor, query))
                .transpose()?;
            let mut records = self.records.lock().expect("search fake lock").clone();
            records.retain(|record| matches_filters(record, &query.filters));
            if let Some(expression) = &query.expression {
                records.retain(|record| expression_matches_document(record, expression));
                for record in &mut records {
                    record.stored.match_fields = expression_match_fields(record, expression);
                }
            }
            records.sort_by(|left, right| stable_compare(&left.stored, &right.stored));
            if !query.per_mailbox {
                // Deduplicate the complete stable result set before applying a
                // cursor. Otherwise the duplicate skipped on page one can become
                // the first record on page two.
                deduplicate(&mut records);
            }
            if let Some(cursor) = cursor.as_ref() {
                records.retain(|record| after_fake_cursor(&record.stored, cursor));
            }
            let aggregate = aggregate(&records, query.aggregate.as_ref());
            let limit = query.page.limit.get() as usize;
            let next_cursor = (records.len() > limit)
                .then(|| encode_fake_cursor(&records[limit - 1].stored, query))
                .transpose()?;
            records.truncate(limit);
            Ok(MessageSearchPage {
                matches: records.into_iter().map(|record| record.stored).collect(),
                aggregate,
                next_cursor,
            })
        }
    }

    #[async_trait::async_trait]
    impl AsyncMessageSearchStore for InMemoryMessageSearchStore {
        async fn search_async(
            &self,
            query: MessageSearchQuery,
            deadline: SearchDeadline,
        ) -> Result<MessageSearchPage, Error> {
            if deadline.remaining().is_zero() {
                return Err(atm_error::atm_message_validation_failed_default(
                    "search deadline must be non-zero",
                ));
            }
            self.search(&query)
        }
    }

    fn matches_filters(record: &InMemorySearchDocument, filters: &SearchFilters) -> bool {
        let stored = &record.stored;
        matches_identity_filters(stored, filters)
            && matches_time_filters(stored, filters)
            && matches_tag_filters(record, filters)
            && matches_workflow_filters(stored, filters)
            && matches_value_filters(record, filters)
    }

    fn matches_identity_filters(stored: &StoredSearchMatch, filters: &SearchFilters) -> bool {
        filters
            .team
            .as_ref()
            .is_none_or(|team| &stored.key.team == team)
            && filters
                .agent
                .as_ref()
                .is_none_or(|agent| &stored.key.agent == agent)
            && filters
                .from_agent
                .as_ref()
                .is_none_or(|agent| &stored.from.agent == agent)
            && filters
                .template_sha
                .as_ref()
                .is_none_or(|sha| stored.template_sha.as_ref() == Some(sha))
            && filters
                .category
                .as_ref()
                .is_none_or(|category| stored.category.as_ref() == Some(category))
    }

    fn matches_time_filters(stored: &StoredSearchMatch, filters: &SearchFilters) -> bool {
        filters.time_range.as_ref().is_none_or(|range| {
            range.since.is_none_or(|since| stored.message_at >= since)
                && range.until.is_none_or(|until| stored.message_at <= until)
        })
    }

    fn matches_tag_filters(record: &InMemorySearchDocument, filters: &SearchFilters) -> bool {
        filters.tags.iter().all(|tag| record.tags.contains(tag))
            && filters.effective_tags.iter().all(|tag| {
                record.stored.workflow.as_ref().is_some_and(|workflow| {
                    workflow
                        .tag_provenance
                        .effective_tags
                        .iter()
                        .any(|actual| actual == tag)
                })
            })
    }

    fn matches_workflow_filters(stored: &StoredSearchMatch, filters: &SearchFilters) -> bool {
        filters.workflow_scope_kind.as_ref().is_none_or(|value| {
            stored
                .workflow
                .as_ref()
                .is_some_and(|workflow| &workflow.snapshot.scope_kind == value)
        }) && filters.workflow_scope_id.as_ref().is_none_or(|value| {
            stored
                .workflow
                .as_ref()
                .is_some_and(|workflow| &workflow.snapshot.scope_id == value)
        }) && filters.workflow_state.as_ref().is_none_or(|value| {
            stored
                .workflow
                .as_ref()
                .is_some_and(|workflow| &workflow.snapshot.state == value)
        }) && filters.workflow_stage.as_ref().is_none_or(|value| {
            stored
                .workflow
                .as_ref()
                .is_some_and(|workflow| &workflow.snapshot.stage == value)
        }) && filters.workflow_transition.as_ref().is_none_or(|value| {
            stored
                .workflow
                .as_ref()
                .is_some_and(|workflow| &workflow.snapshot.transition == value)
        }) && filters.workflow_iteration.as_ref().is_none_or(|value| {
            stored
                .workflow
                .as_ref()
                .is_some_and(|workflow| workflow.snapshot.iteration.as_ref() == Some(value))
        })
    }

    fn matches_value_filters(record: &InMemorySearchDocument, filters: &SearchFilters) -> bool {
        filters
            .vars
            .iter()
            .all(|(key, value)| record.vars.get(key) == Some(value))
            && filters
                .template_metadata
                .iter()
                .all(|(key, matcher)| match matcher {
                    SearchMetadataMatch::Exact(value) => {
                        record.template_metadata.get(key) == Some(value)
                    }
                    SearchMetadataMatch::Prefix(value) => record
                        .template_metadata
                        .get(key)
                        .is_some_and(|actual| actual.as_str().starts_with(value.as_str())),
                })
    }

    fn stable_compare(left: &StoredSearchMatch, right: &StoredSearchMatch) -> std::cmp::Ordering {
        right
            .message_at
            .cmp(&left.message_at)
            .then_with(|| left.key.team.cmp(&right.key.team))
            .then_with(|| left.key.agent.cmp(&right.key.agent))
            .then_with(|| left.key.message_key.cmp(&right.key.message_key))
    }

    fn aggregate(
        records: &[InMemorySearchDocument],
        aggregate: Option<&SimpleAggregate>,
    ) -> Option<SearchAggregate> {
        match aggregate {
            None => None,
            Some(SimpleAggregate::Count) => Some(SearchAggregate::Count {
                value: records.len() as u64,
            }),
            Some(SimpleAggregate::Min(field)) => Some(SearchAggregate::Timestamp {
                field: *field,
                value: records.iter().map(|record| record.stored.message_at).min(),
            }),
            Some(SimpleAggregate::Max(field)) => Some(SearchAggregate::Timestamp {
                field: *field,
                value: records.iter().map(|record| record.stored.message_at).max(),
            }),
            Some(SimpleAggregate::GroupBy(by)) => {
                let mut groups = BTreeMap::new();
                for record in records {
                    let stored = &record.stored;
                    let key = match by {
                        SearchGroupBy::Field(SearchGroupField::Team) => stored.key.team.to_string(),
                        SearchGroupBy::Field(SearchGroupField::Agent) => {
                            stored.key.agent.to_string()
                        }
                        SearchGroupBy::Field(SearchGroupField::FromAgent) => {
                            stored.from.agent.to_string()
                        }
                        SearchGroupBy::Field(SearchGroupField::TemplateType) => {
                            stored.template_type.clone().unwrap_or_default()
                        }
                        SearchGroupBy::Field(SearchGroupField::Category) => {
                            stored.category.clone().unwrap_or_default()
                        }
                        SearchGroupBy::Field(SearchGroupField::WorkflowScopeKind) => stored
                            .workflow
                            .as_ref()
                            .map(|workflow| workflow.snapshot.scope_kind.to_string())
                            .unwrap_or_default(),
                        SearchGroupBy::Field(SearchGroupField::WorkflowState) => stored
                            .workflow
                            .as_ref()
                            .map(|workflow| workflow.snapshot.state.to_string())
                            .unwrap_or_default(),
                        SearchGroupBy::Field(SearchGroupField::WorkflowStage) => stored
                            .workflow
                            .as_ref()
                            .map(|workflow| workflow.snapshot.stage.to_string())
                            .unwrap_or_default(),
                        SearchGroupBy::Field(SearchGroupField::WorkflowTransition) => stored
                            .workflow
                            .as_ref()
                            .map(|workflow| workflow.snapshot.transition.to_string())
                            .unwrap_or_default(),
                        SearchGroupBy::Var(key) => record
                            .vars
                            .get(key)
                            .map(|value| value.as_str().to_owned())
                            .unwrap_or_default(),
                    };
                    *groups.entry(key).or_insert(0_u64) += 1;
                }
                Some(SearchAggregate::Groups {
                    by: by.clone(),
                    groups: groups
                        .into_iter()
                        .map(|(key, count)| SearchGroup { key, count })
                        .collect(),
                })
            }
        }
    }

    fn expression_match_fields(
        record: &InMemorySearchDocument,
        expression: &SearchExpression,
    ) -> Vec<SearchMatchField> {
        let mut fields = Vec::new();
        collect_positive_match_fields(record, expression, &mut fields);
        fields.sort();
        fields.dedup();
        fields
    }

    fn collect_positive_match_fields(
        record: &InMemorySearchDocument,
        expression: &SearchExpression,
        matched: &mut Vec<SearchMatchField>,
    ) {
        match expression {
            SearchExpression::Atom(atom) => {
                for (field, text) in searchable_fields(record) {
                    if text.to_lowercase().contains(&atom.text().to_lowercase()) {
                        matched.push(field);
                    }
                }
            }
            SearchExpression::All(children) | SearchExpression::Any(children) => {
                for child in children {
                    collect_positive_match_fields(record, child, matched);
                }
            }
            SearchExpression::Not(_) => {}
            SearchExpression::Near {
                terms,
                max_distance,
            } => {
                for (field, text) in searchable_fields(record) {
                    if near_matches_text(&text, terms, *max_distance) {
                        matched.push(field);
                    }
                }
            }
        }
    }

    fn searchable_fields(record: &InMemorySearchDocument) -> Vec<(SearchMatchField, String)> {
        vec![
            (SearchMatchField::BodyText, record.body_text.clone()),
            (SearchMatchField::Summary, record.summary.clone()),
            (SearchMatchField::Tag, record.tags.join(" ")),
            (
                SearchMatchField::VarValue,
                record
                    .vars
                    .values()
                    .map(|value| value.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            (
                SearchMatchField::FromAgent,
                record.stored.from.agent.to_string(),
            ),
            (
                SearchMatchField::TemplateContent,
                record.template_content.clone(),
            ),
        ]
    }

    fn searchable_message_fields(
        record: &InMemorySearchDocument,
    ) -> Vec<(SearchMatchField, String)> {
        searchable_fields(record)
            .into_iter()
            .filter(|(field, _)| *field != SearchMatchField::TemplateContent)
            .collect()
    }

    fn expression_matches_document(
        record: &InMemorySearchDocument,
        expression: &SearchExpression,
    ) -> bool {
        // SQLite keeps message and template FTS projections separate. Preserve that
        // rule in the fake: boolean terms may not be satisfied across projections.
        expression_matches_fields(expression, &searchable_message_fields(record))
            || expression_matches_fields(
                expression,
                &[(
                    SearchMatchField::TemplateContent,
                    record.template_content.clone(),
                )],
            )
    }

    fn expression_matches_fields(
        expression: &SearchExpression,
        fields: &[(SearchMatchField, String)],
    ) -> bool {
        match expression {
            SearchExpression::Atom(atom) => fields
                .iter()
                .any(|(_, text)| text.to_lowercase().contains(&atom.text().to_lowercase())),
            SearchExpression::All(children) => children
                .iter()
                .all(|child| expression_matches_fields(child, fields)),
            SearchExpression::Any(children) => children
                .iter()
                .any(|child| expression_matches_fields(child, fields)),
            SearchExpression::Not(child) => !expression_matches_fields(child, fields),
            SearchExpression::Near {
                terms,
                max_distance,
            } => fields
                .iter()
                .any(|(_, text)| near_matches_text(text, terms, *max_distance)),
        }
    }

    fn near_matches_text(text: &str, terms: &[SearchAtom], max_distance: u8) -> bool {
        let tokens = text
            .split(|character: char| !character.is_alphanumeric())
            .filter(|token| !token.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        let positions = terms
            .iter()
            .map(|term| {
                let needle = term.text().to_lowercase();
                tokens.iter().position(|token| token == &needle)
            })
            .collect::<Option<Vec<_>>>();
        let Some(positions) = positions else {
            return false;
        };
        let first = *positions
            .iter()
            .min()
            .expect("terms are validated non-empty");
        let last = *positions
            .iter()
            .max()
            .expect("terms are validated non-empty");
        last.saturating_sub(first)
            .saturating_sub(positions.len().saturating_sub(1))
            <= usize::from(max_distance)
    }

    #[derive(Serialize, Deserialize)]
    struct FakeCursorTuple(String, String, String, String, String);

    fn encode_fake_cursor(
        record: &StoredSearchMatch,
        query: &MessageSearchQuery,
    ) -> Result<SearchCursor, Error> {
        SearchCursor::new(
            serde_json::to_string(&FakeCursorTuple(
                query_signature(query),
                record.message_at.to_string(),
                record.key.team.to_string(),
                record.key.agent.to_string(),
                record.key.message_key.to_string(),
            ))
            .expect("fake cursor tuple serializes"),
        )
    }

    fn decode_fake_cursor(
        cursor: &SearchCursor,
        query: &MessageSearchQuery,
    ) -> Result<FakeCursorTuple, Error> {
        let tuple = serde_json::from_str::<FakeCursorTuple>(cursor.as_str()).map_err(|_| {
            atm_error::atm_message_validation_failed_default(
                "search cursor is malformed or belongs to a different query",
            )
        })?;
        if tuple.0 != query_signature(query) {
            return Err(atm_error::atm_message_validation_failed_default(
                "search cursor is malformed or belongs to a different query",
            ));
        }
        Ok(tuple)
    }

    fn after_fake_cursor(record: &StoredSearchMatch, cursor: &FakeCursorTuple) -> bool {
        cursor
            .1
            .cmp(&record.message_at.to_string())
            .then_with(|| record.key.team.to_string().cmp(&cursor.2))
            .then_with(|| record.key.agent.to_string().cmp(&cursor.3))
            .then_with(|| record.key.message_key.to_string().cmp(&cursor.4))
            .is_gt()
    }

    fn query_signature(query: &MessageSearchQuery) -> String {
        let mut signature_query = query.clone();
        signature_query.page.cursor = None;
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in format!("{signature_query:?}").bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}")
    }

    fn deduplicate(records: &mut Vec<InMemorySearchDocument>) {
        let mut seen = std::collections::BTreeSet::new();
        records.retain(|record| {
            let stored = &record.stored;
            let key = stored.message_id.clone().unwrap_or_else(|| {
                format!(
                    "{}\u{1f}{}\u{1f}{}",
                    stored.key.team, stored.key.agent, stored.key.message_key
                )
            });
            seen.insert(key)
        });
    }
}
#[cfg(any(test, feature = "test-utils"))]
pub use implementation::{InMemoryMessageSearchStore, InMemorySearchDocument};
