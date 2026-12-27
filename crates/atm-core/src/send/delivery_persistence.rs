use crate::schema::InboxMessage;
use atm_storage::{AgentName, AtmError, Message, TaskCloseOutcome};

use super::WarningEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeliveryPersistenceDisposition {
    Persisted,
}

/// Transient classification of one immutable-ULID storage attempt. This is
/// deliberately not durable delivery state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DuplicateWriteDisposition {
    NotDuplicate,
    AlreadyDeliveredRemote,
    SameStorePeerReceipt,
}

#[derive(Debug, Clone)]
pub(crate) struct DeliveryPersistenceResult {
    pub(crate) disposition: DeliveryPersistenceDisposition,
    #[cfg(test)]
    pub(crate) duplicate_disposition: DuplicateWriteDisposition,
    /// True only when this write inserted the immutable message record.
    /// Replays of the same ULID are durable no-ops and must not re-run the
    /// daemon-owned post-write action.
    pub(crate) newly_persisted: bool,
    pub(crate) original_message: InboxMessage,
    pub(crate) already_closed: Option<TaskCloseOutcome>,
    pub(crate) task_assignee: Option<AgentName>,
    pub(crate) queued_position: Option<u32>,
    pub(crate) reassign_notice: Option<Message>,
    pub(crate) task_rejection: Option<AtmError>,
    pub(crate) warnings: Vec<WarningEntry>,
    pub(crate) operation: Result<(), AtmError>,
    pub(crate) task_events: Vec<atm_storage::TaskEventRow>,
}

impl DeliveryPersistenceResult {
    pub(crate) fn with_committed_task_write(
        mut self,
        operation: Result<(), AtmError>,
        task_events: Vec<atm_storage::TaskEventRow>,
    ) -> Self {
        if operation.is_err() {
            self.newly_persisted = false;
        }
        self.operation = operation;
        self.task_events = task_events;
        self
    }

    pub(crate) fn persisted(original_message: InboxMessage) -> Self {
        Self {
            disposition: DeliveryPersistenceDisposition::Persisted,
            #[cfg(test)]
            duplicate_disposition: DuplicateWriteDisposition::NotDuplicate,
            newly_persisted: true,
            original_message,
            already_closed: None,
            task_assignee: None,
            queued_position: None,
            reassign_notice: None,
            task_rejection: None,
            warnings: Vec::new(),
            operation: Ok(()),
            task_events: Vec::new(),
        }
    }

    pub(crate) fn already_persisted(original_message: InboxMessage) -> Self {
        Self {
            disposition: DeliveryPersistenceDisposition::Persisted,
            #[cfg(test)]
            duplicate_disposition: DuplicateWriteDisposition::AlreadyDeliveredRemote,
            newly_persisted: false,
            original_message,
            already_closed: None,
            task_assignee: None,
            queued_position: None,
            reassign_notice: None,
            task_rejection: None,
            warnings: Vec::new(),
            operation: Ok(()),
            task_events: Vec::new(),
        }
    }

    pub(crate) fn same_store_peer_receipt(original_message: InboxMessage) -> Self {
        Self {
            disposition: DeliveryPersistenceDisposition::Persisted,
            #[cfg(test)]
            duplicate_disposition: DuplicateWriteDisposition::SameStorePeerReceipt,
            newly_persisted: false,
            original_message,
            already_closed: None,
            task_assignee: None,
            queued_position: None,
            reassign_notice: None,
            task_rejection: None,
            warnings: Vec::new(),
            operation: Ok(()),
            task_events: Vec::new(),
        }
    }

    pub(crate) fn requires_post_write(&self) -> bool {
        self.newly_persisted
    }

    #[must_use]
    pub(crate) fn with_already_closed(mut self, already_closed: Option<TaskCloseOutcome>) -> Self {
        self.already_closed = already_closed;
        self
    }

    #[must_use]
    pub(crate) fn with_task_assignee(mut self, task_assignee: Option<AgentName>) -> Self {
        self.task_assignee = task_assignee;
        self
    }

    #[must_use]
    pub(crate) fn with_assignment_metadata(
        mut self,
        queued_position: Option<u32>,
        reassign_notice: Option<Message>,
    ) -> Self {
        self.queued_position = queued_position;
        self.reassign_notice = reassign_notice;
        self
    }

    #[must_use]
    pub(crate) fn with_task_rejection(mut self, task_rejection: Option<AtmError>) -> Self {
        if task_rejection.is_some() {
            // The writer retained this report without task linkage. Keep the
            // post-write snapshot identical so hook routing observes an
            // ordinary message rather than the rejected task operation.
            self.original_message.task_id = None;
            self.original_message.task_op = None;
            self.original_message.task_complete = None;
            self.original_message.placement = None;
            self.task_assignee = None;
        }
        self.task_rejection = task_rejection;
        self
    }
}
