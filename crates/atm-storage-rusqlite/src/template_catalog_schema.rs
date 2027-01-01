//! SQLite-owned schema and writer submission seam for immutable templates.
//!
//! Keeping this beside the catalog adapter prevents the generic shared-database
//! root from accumulating feature-specific DDL or capability methods.

use crate::shared_db::{SharedDb, SharedDbTarget, SqliteConnection, ensure_column, sqlite_error};
use crate::shared_db_support::ensure_columns;
use crate::writer::{WriteOp, WriteOpResult};
use atm_storage::{
    DecomposedMessageAdmission, DecomposedMessageAdmissionOutcome, TemplateRegistration,
    TemplateRegistrationOutcome,
};
use rusqlite::{Transaction, TransactionBehavior};
use sc_error::Error;

const TEMPLATE_CATALOG_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS message_templates (
    template_sha TEXT NOT NULL PRIMARY KEY,
    template_type TEXT NULL,
    template_name TEXT NULL,
    content_bytes BLOB NOT NULL,
    content_text TEXT NOT NULL,
    output_format TEXT NULL,
    schema_json TEXT NOT NULL DEFAULT '{}',
    first_seen_at TEXT NOT NULL,
    first_seen_by TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_message_templates_type
    ON message_templates(template_type) WHERE template_type IS NOT NULL;
"#;

const DECOMPOSED_MESSAGES_VIEW_CREATE: &str = r#"
CREATE VIEW decomposed_messages AS
SELECT m.team, m.agent, m.from_agent, m.message_at, m.message_id,
       m.template_sha, t.template_type, m.vars_json,
       m.category, m.tags_json, m.tags_json AS instance_tags_json, m.summary,
       m.workflow_scope_kind, m.workflow_scope_id, m.workflow_state,
       m.workflow_stage, m.workflow_transition, m.workflow_iteration,
       m.applied_template_tags_json,
       CASE WHEN m.workflow_scope_kind IS NULL THEN NULL ELSE COALESCE((
           SELECT json_group_array(effective.value)
           FROM json_each(COALESCE(m.effective_tags_json, '[]')) AS effective
           WHERE NOT EXISTS (
               SELECT 1 FROM json_each(COALESCE(m.tags_json, '[]')) AS instance
               WHERE instance.value = effective.value
           )
           AND NOT EXISTS (
               SELECT 1 FROM json_each(COALESCE(m.applied_template_tags_json, '[]')) AS applied
               WHERE applied.value = effective.value
           )
       ), '[]') END AS derived_tags_json,
       m.effective_tags_json,
       s.read, s.acknowledged_at, s.pending_ack_at
FROM mail_messages m
JOIN message_templates t ON t.template_sha = m.template_sha
LEFT JOIN mail_message_states s
  ON (s.team, s.agent, s.message_key) = (m.team, m.agent, m.message_key)
WHERE m.template_sha IS NOT NULL;
"#;

pub(crate) fn ensure_schema(
    connection: &mut SqliteConnection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    ensure_catalog_schema(connection, target)?;
    // `execute_batch` runs each statement in autocommit mode unless the
    // caller supplies a transaction. Keeping the drop and create together
    // prevents another process running startup migration from observing the
    // view's intentional replacement gap on the host-scoped database.
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| {
            sqlite_error(
                target,
                "failed to begin decomposed_messages view replacement",
                error,
            )
        })?;
    transaction
        .execute_batch("DROP VIEW IF EXISTS decomposed_messages;")
        .map_err(|error| sqlite_error(target, "failed to drop decomposed_messages view", error))?;
    create_decomposed_messages_view(&transaction, target)?;
    transaction.commit().map_err(|error| {
        sqlite_error(
            target,
            "failed to commit decomposed_messages view replacement",
            error,
        )
    })
}

/// Re-runs the catalog migrations and restores the view inside a caller-owned
/// transaction, as required by the legacy `mail_messages` table rebuild.
pub(crate) fn ensure_schema_in_transaction(
    transaction: &Transaction<'_>,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    ensure_catalog_schema(transaction, target)?;
    create_decomposed_messages_view(transaction, target)
}

fn ensure_catalog_schema(
    connection: &SqliteConnection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    ensure_mail_message_template_columns(connection, target)?;
    connection
        .execute_batch(TEMPLATE_CATALOG_DDL)
        .map_err(|error| {
            sqlite_error(
                target,
                "failed to initialize template catalog schema",
                error,
            )
        })?;
    // A NULL format is deliberately retained for rows admitted before AN.13.
    // Do not backfill from bytes, metadata, or an arbitrary historical path:
    // only a current adapter admission can supply a trustworthy contract.
    ensure_column(
        connection,
        target,
        "message_templates",
        "output_format",
        "ALTER TABLE message_templates ADD COLUMN output_format TEXT NULL;",
    )?;
    Ok(())
}

fn create_decomposed_messages_view(
    connection: &SqliteConnection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    connection
        .execute_batch(DECOMPOSED_MESSAGES_VIEW_CREATE)
        .map_err(|error| sqlite_error(target, "failed to create decomposed_messages view", error))
}

/// Applies catalog-owned compatibility columns before the catalog view refers
/// to them. Keeping these migrations with the catalog DDL prevents the generic
/// shared database root from owning feature-specific schema policy.
fn ensure_mail_message_template_columns(
    connection: &SqliteConnection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    const TEMPLATE_COLUMNS: &[(&str, &str, &str)] = &[
        (
            "mail_messages",
            "template_sha",
            "ALTER TABLE mail_messages ADD COLUMN template_sha TEXT NULL;",
        ),
        (
            "mail_messages",
            "vars_json",
            "ALTER TABLE mail_messages ADD COLUMN vars_json TEXT NULL;",
        ),
        (
            "mail_messages",
            "category",
            "ALTER TABLE mail_messages ADD COLUMN category TEXT NULL;",
        ),
        (
            "mail_messages",
            "content_format",
            "ALTER TABLE mail_messages ADD COLUMN content_format TEXT NULL;",
        ),
        (
            "mail_messages",
            "tags_json",
            "ALTER TABLE mail_messages ADD COLUMN tags_json TEXT NOT NULL DEFAULT '[]';",
        ),
        (
            "mail_messages",
            "workflow_scope_kind",
            "ALTER TABLE mail_messages ADD COLUMN workflow_scope_kind TEXT NULL;",
        ),
        (
            "mail_messages",
            "workflow_scope_id",
            "ALTER TABLE mail_messages ADD COLUMN workflow_scope_id TEXT NULL;",
        ),
        (
            "mail_messages",
            "workflow_state",
            "ALTER TABLE mail_messages ADD COLUMN workflow_state TEXT NULL;",
        ),
        (
            "mail_messages",
            "workflow_stage",
            "ALTER TABLE mail_messages ADD COLUMN workflow_stage TEXT NULL;",
        ),
        (
            "mail_messages",
            "workflow_transition",
            "ALTER TABLE mail_messages ADD COLUMN workflow_transition TEXT NULL;",
        ),
        (
            "mail_messages",
            "workflow_iteration",
            "ALTER TABLE mail_messages ADD COLUMN workflow_iteration TEXT NULL;",
        ),
        (
            "mail_messages",
            "applied_template_tags_json",
            "ALTER TABLE mail_messages ADD COLUMN applied_template_tags_json TEXT NULL;",
        ),
        (
            "mail_messages",
            "effective_tags_json",
            "ALTER TABLE mail_messages ADD COLUMN effective_tags_json TEXT NULL;",
        ),
    ];
    ensure_columns(connection, target, TEMPLATE_COLUMNS)
}

impl SharedDb {
    pub(crate) fn submit_template_registration(
        &self,
        request: TemplateRegistration,
    ) -> Result<TemplateRegistrationOutcome, Error> {
        match self.submit_writer_op(WriteOp::RegisterTemplate(Box::new(request)))? {
            WriteOpResult::TemplateRegistration(outcome) => Ok(outcome),
            other => Err(atm_error::atm_daemon_unavailable_default(format!(
                "sqlite writer returned the wrong result for template registration: {other:?}"
            ))),
        }
    }

    pub(crate) fn submit_decomposed_message_admission(
        &self,
        admission: DecomposedMessageAdmission,
    ) -> Result<DecomposedMessageAdmissionOutcome, Error> {
        match self.submit_writer_op(WriteOp::AdmitDecomposedMessage(Box::new(admission)))? {
            WriteOpResult::DecomposedMessageAdmission(outcome) => Ok(outcome),
            other => Err(atm_error::atm_daemon_unavailable_default(format!(
                "sqlite writer returned the wrong result for decomposed message admission: {other:?}"
            ))),
        }
    }
}
