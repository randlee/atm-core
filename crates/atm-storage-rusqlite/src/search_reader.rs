//! Bounded backend-owned reader lane for typed search.

use std::time::Duration;

use atm_storage::{MessageSearchPage, MessageSearchQuery};

use sc_error::Error;

use crate::mailbox_reader::read_lane_storage_error;
use crate::reader_pool::{ReaderPool, ReaderPoolConfig};
use crate::search_store::execute_search;

pub(crate) struct SearchReader {
    pool: ReaderPool,
    request_deadline: Duration,
}

impl std::fmt::Debug for SearchReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SearchReader")
            .finish_non_exhaustive()
    }
}

impl SearchReader {
    pub(crate) fn new(pool: ReaderPool, config: ReaderPoolConfig) -> Self {
        Self {
            request_deadline: config.request_deadline,
            pool,
        }
    }

    pub(crate) fn submit(&self, query: MessageSearchQuery) -> Result<MessageSearchPage, Error> {
        self.pool
            .submit_tool_blocking(self.request_deadline, move |connection, target| {
                execute_search(&query, connection, target).map_err(read_lane_storage_error)
            })
            .map_err(Error::from)
    }

    pub(crate) async fn submit_async(
        &self,
        query: MessageSearchQuery,
        timeout: Duration,
    ) -> Result<MessageSearchPage, Error> {
        self.pool
            .submit_tool(timeout, move |connection, target| {
                execute_search(&query, connection, target).map_err(read_lane_storage_error)
            })
            .await
            .map_err(Error::from)
    }
}

#[cfg(test)]
mod tests {
    use crate::SqliteStorageBackend;
    use atm_storage::{MessageSearchQuery, SearchDeadline};
    use std::time::Duration;

    #[tokio::test]
    async fn production_sqlite_reader_executes_the_typed_search_port() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let page = backend
            .async_message_search_store()
            .search_async(
                MessageSearchQuery::default(),
                SearchDeadline::new(Duration::from_secs(1)).expect("deadline"),
            )
            .await
            .expect("reader lane response");
        assert!(page.matches.is_empty());
    }

    #[tokio::test]
    async fn expired_search_uses_the_real_reader_lane() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let db = backend.shared_db_for_test();
        let error = db
            .search_reader
            .submit_async(MessageSearchQuery::default(), Duration::ZERO)
            .await
            .expect_err("expired search must not execute");
        assert!(error.is(atm_error::ATM_MAILBOX_LOCK_TIMEOUT));
        assert!(atm_error::render(&error).contains("variant=deadline_expired"));
    }
}
