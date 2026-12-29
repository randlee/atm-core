use std::path::Path;
use std::sync::Arc;

use atm_storage::contract::{
    AcknowledgementCommit, AcknowledgementReplyBuilder, AcknowledgementSource,
};
#[cfg(any(test, feature = "test-utils"))]
use std::sync::Mutex;
use std::sync::OnceLock;

use atm_storage::{
    AckRequirementState, Message as SharedMessage, MessageQuery, derive_ack_requirement,
};

use crate::boundary;
use crate::service_runtime::LocalServiceRuntime;
use crate::types::{AgentName, TeamName};
#[cfg(any(test, feature = "test-utils"))]
use atm_storage::MailboxBucketCounts;
use sc_error::Error;

type DefaultRuntimeFactory = fn() -> Result<LocalServiceRuntime, Error>;

#[derive(Clone)]
enum DefaultRuntimeProvider {
    Factory(DefaultRuntimeFactory),
}

static DEFAULT_RUNTIME_PROVIDER: OnceLock<DefaultRuntimeProvider> = OnceLock::new();
#[cfg(any(test, feature = "test-utils"))]
static TEST_DEFAULT_RUNTIME_PROVIDER: OnceLock<Mutex<Option<DefaultRuntimeProvider>>> =
    OnceLock::new();

#[cfg(any(test, feature = "test-utils"))]
fn test_default_runtime_provider() -> &'static Mutex<Option<DefaultRuntimeProvider>> {
    TEST_DEFAULT_RUNTIME_PROVIDER.get_or_init(|| Mutex::new(None))
}

pub(crate) fn install_default_runtime_factory(factory: DefaultRuntimeFactory) {
    #[cfg(any(test, feature = "test-utils"))]
    {
        *test_default_runtime_provider()
            .lock()
            .expect("test default runtime provider") =
            Some(DefaultRuntimeProvider::Factory(factory));
    }
    let _ = DEFAULT_RUNTIME_PROVIDER.set(DefaultRuntimeProvider::Factory(factory));
}

pub(crate) fn default_runtime() -> Result<LocalServiceRuntime, Error> {
    #[cfg(any(test, feature = "test-utils"))]
    if let Some(provider) = test_default_runtime_provider()
        .lock()
        .expect("test default runtime provider")
        .clone()
    {
        return match provider {
            DefaultRuntimeProvider::Factory(factory) => factory(),
        };
    }

    DEFAULT_RUNTIME_PROVIDER
        .get()
        .cloned()
        .ok_or_else(|| {
            atm_error::atm_daemon_unavailable_default(
                "durable retained runtime is unavailable because no default runtime factory is installed",
            )

        })
        .and_then(|provider| match provider {
            DefaultRuntimeProvider::Factory(factory) => factory(),
        })
}

pub(crate) trait RetainedMailboxRuntime {
    /// The one sealed acknowledgement-admission operation. Implementations
    /// must resolve the pending source and commit the reply/source pair as one
    /// transaction; application callers cannot compose a source read with a
    /// later write.
    fn acknowledge_message_atomically(
        &self,
        source: &AcknowledgementSource,
        builder: Arc<dyn AcknowledgementReplyBuilder>,
    ) -> Result<AcknowledgementCommit, Error>;
    fn query_mailbox_metadata_rows(
        &self,
        home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
        limit: Option<usize>,
    ) -> Result<Vec<boundary::MailboxMetadataRow>, Error>;
    #[cfg(any(test, feature = "test-utils"))]
    fn query_mailbox_bucket_counts(
        &self,
        _team: &TeamName,
        _agent: &AgentName,
    ) -> Result<Option<MailboxBucketCounts>, Error> {
        Ok(None)
    }
    fn load_message_record(
        &self,
        home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
        message_key: &boundary::MessageKey,
    ) -> Result<Option<boundary::Message>, Error>;
    /// Resolves a decomposed body through the core renderer port when the
    /// runtime has one installed. Compatibility test runtimes retain plain
    /// envelopes through the default implementation.
    fn render_message_body(
        &self,
        message_key: &boundary::MessageKey,
        message_id: Option<crate::schema::AtmMessageId>,
        envelope: &crate::schema::InboxMessage,
    ) -> Result<crate::schema::InboxMessage, Error> {
        let _ = (message_key, message_id);
        Ok(envelope.clone())
    }
    /// Provenance-aware admission with the governed task-close result from
    /// the same durable writer transaction.
    fn admit_message_record_with_outcome(
        &self,
        home_dir: &Path,
        record: boundary::Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, Error>;
    fn persist_message_record(&self, record: boundary::Message) -> Result<(), Error>;
    fn persist_message_records_atomically(
        &self,
        records: Vec<boundary::Message>,
    ) -> Result<(), Error> {
        for record in records {
            self.persist_message_record(record)?;
        }
        Ok(())
    }
    fn persist_message_state(&self, state: boundary::MailMessageState) -> Result<(), Error>;
    fn persist_message_state_with_origin(
        &self,
        state: boundary::MailMessageState,
        origin: atm_storage::MessageWriteOrigin,
    ) -> Result<(), Error> {
        if origin == atm_storage::MessageWriteOrigin::Local {
            self.persist_message_state(state)
        } else {
            Err(atm_error::atm_message_validation_failed_default(
                "mailbox runtime does not implement fenced message-state transition",
            ))
        }
    }
}

impl RetainedMailboxRuntime for LocalServiceRuntime {
    fn acknowledge_message_atomically(
        &self,
        source: &AcknowledgementSource,
        builder: Arc<dyn AcknowledgementReplyBuilder>,
    ) -> Result<AcknowledgementCommit, Error> {
        self.message_store
            .acknowledge_message_atomically(source, builder)
    }

    fn query_mailbox_metadata_rows(
        &self,
        _home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
        limit: Option<usize>,
    ) -> Result<Vec<boundary::MailboxMetadataRow>, Error> {
        self.message_store
            .list_messages(&MessageQuery {
                team: team.clone(),
                agent: agent.clone(),
                sender: None,
                task_id: None,
                limit,
            })
            .map(|messages| {
                messages
                    .into_iter()
                    .map(shared_message_to_metadata_row)
                    .collect()
            })
    }

    #[cfg(any(test, feature = "test-utils"))]
    fn query_mailbox_bucket_counts(
        &self,
        team: &TeamName,
        agent: &AgentName,
    ) -> Result<Option<MailboxBucketCounts>, Error> {
        self.message_store.mailbox_bucket_counts(team, agent)
    }

    fn load_message_record(
        &self,
        _home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
        message_key: &boundary::MessageKey,
    ) -> Result<Option<boundary::Message>, Error> {
        Ok(self
            .message_store
            .load_message(message_key)?
            .filter(|message| &message.team == team && &message.agent == agent)
            .map(shared_message_to_record))
    }

    fn render_message_body(
        &self,
        message_key: &boundary::MessageKey,
        message_id: Option<crate::schema::AtmMessageId>,
        envelope: &crate::schema::InboxMessage,
    ) -> Result<crate::schema::InboxMessage, Error> {
        let Some(catalog) = self.template_catalog_store.as_deref() else {
            return Ok(envelope.clone());
        };
        crate::read::render::render_message_body(
            catalog,
            self.template_composer.as_deref(),
            message_key,
            message_id,
            envelope,
        )
    }

    fn admit_message_record_with_outcome(
        &self,
        _home_dir: &Path,
        record: boundary::Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, Error> {
        self.message_store
            .admit_message_with_provenance(&record, provenance)
    }

    fn persist_message_record(&self, record: boundary::Message) -> Result<(), Error> {
        self.message_store.save_message(&SharedMessage {
            team: record.team,
            agent: record.agent,
            message_key: record.message_key,
            envelope: record.envelope,
        })
    }

    fn persist_message_records_atomically(
        &self,
        records: Vec<boundary::Message>,
    ) -> Result<(), Error> {
        let records = records
            .into_iter()
            .map(|record| SharedMessage {
                team: record.team,
                agent: record.agent,
                message_key: record.message_key,
                envelope: record.envelope,
            })
            .collect::<Vec<_>>();
        self.message_store.save_messages_atomically(&records)
    }

    fn persist_message_state(&self, state: boundary::MailMessageState) -> Result<(), Error> {
        self.persist_message_state_with_origin(state, atm_storage::MessageWriteOrigin::Local)
    }

    fn persist_message_state_with_origin(
        &self,
        state: boundary::MailMessageState,
        origin: atm_storage::MessageWriteOrigin,
    ) -> Result<(), Error> {
        if state.deleted_at.is_some() {
            return self
                .message_store
                .delete_message_with_origin(&state.message_key, origin);
        }
        if origin != atm_storage::MessageWriteOrigin::Local {
            return Err(atm_error::atm_message_validation_failed_default(
                "cron provenance is supported only for atomic mailbox deletion",
            ));
        }

        let mut message = self
            .message_store
            .load_message(&state.message_key)?
            .filter(|message| message.team == state.team && message.agent == state.agent)
            .ok_or_else(|| {
                atm_error::atm_mailbox_read_failed(format!(
                    "message {} was not found for {}@{} while updating mailbox state",
                    state.message_key.as_ref(),
                    state.agent.as_str(),
                    state.team.as_str(),
                ))
            })?;
        message.envelope.read = state.read;
        message.envelope.pending_ack_at = state.pending_ack_at;
        message.envelope.acknowledged_at = state.acknowledged_at;
        message.envelope.expires_at = state.expires_at;
        self.message_store.save_message(&message)
    }
}

fn shared_message_to_record(message: SharedMessage) -> boundary::Message {
    boundary::Message {
        team: message.team,
        agent: message.agent,
        message_key: message.message_key,
        envelope: message.envelope,
    }
}

fn shared_message_to_metadata_row(message: SharedMessage) -> boundary::MailboxMetadataRow {
    let ack_requirement = derive_ack_requirement(&message.envelope);
    boundary::MailboxMetadataRow {
        message_key: message.message_key.clone(),
        message_id: message.envelope.message_id,
        parent_message_id: message.envelope.parent_message_id,
        thread_mode: message.envelope.thread_mode,
        from_agent: message.envelope.from,
        source_chat_id: message.envelope.source_chat_id,
        destination_chat_id: message.envelope.destination_chat_id,
        summary: message.envelope.summary,
        message_at: message.envelope.timestamp,
        read: message.envelope.read,
        requires_ack: !matches!(ack_requirement, AckRequirementState::NotRequired),
        pending_ack: matches!(ack_requirement, AckRequirementState::RequiredPending),
        acknowledged_at: message.envelope.acknowledged_at,
        expires_at: message.envelope.expires_at,
        task_id: message.envelope.task_id,
    }
}
