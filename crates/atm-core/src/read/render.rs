//! Core-owned render-on-read policy for decomposed mailbox records.
//!
//! The storage layer supplies immutable bytes and merged variables while the
//! composition root supplies the renderer port. Keeping this operation here
//! prevents read surfaces from depending on SQLite or the sc-compose adapter.
//! Legacy rows with referenced variables that are undeclared or absent fail
//! closed on every render-on-read surface with a typed template error.

use atm_storage::{MergedVarsJson, StoredTemplate, TemplateCatalogStore};

use crate::boundary::{RenderedBody, TemplateComposer, TemplateSource};
use crate::schema::{AtmMessageId, InboxMessage};
use sc_error::Error;

/// Render one stored template without making filesystem or resolver calls.
///
/// This is intentionally a pure function of the immutable catalog row and the
/// already-merged variables captured at admission time.
pub fn render_decomposed(
    composer: &dyn TemplateComposer,
    template: &StoredTemplate,
    vars: &MergedVarsJson,
) -> Result<RenderedBody, Error> {
    let output_format = template.output_format.ok_or_else(|| {
        atm_error::atm_mailbox_read_failed(
            "stored template is legacy/unverified for output format; re-register the source through the current adapter before checked rendering",
        )
    })?;
    let source = TemplateSource::stored(template.content_bytes.clone(), Some(output_format));
    composer
        .render_without_includes(&source, vars.as_map())
        .map_err(|error| {
            let template_name = template
                .template_name
                .as_deref()
                .unwrap_or(template.sha.as_str());
            let message = format!(
                "stored template {template_name}: {}",
                error.fields().message
            );
            error.with_message(message)
        })
}

/// Render a durable envelope when its message key has decomposition columns.
///
/// The returned envelope is suitable for every presentation surface. For a
/// decomposed row its summary is refreshed from the rendered prefix so list
/// and peek snippets never rely on the nullable storage body column.
pub(crate) fn render_message_body(
    catalog: &dyn TemplateCatalogStore,
    composer: Option<&dyn TemplateComposer>,
    key: &crate::boundary::MessageKey,
    message_id: Option<AtmMessageId>,
    envelope: &InboxMessage,
) -> Result<InboxMessage, Error> {
    let Some(decomposed) = catalog.load_decomposed_message(key)? else {
        return Ok(envelope.clone());
    };
    let message_label = message_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| "<none>".to_string());
    let template_sha = decomposed.template_sha.clone();
    let composer = composer.ok_or_else(|| {
        atm_error::atm_mailbox_read_failed(format!(
            "decomposed message_id {message_label} template_sha {template_sha} cannot be rendered because no TemplateComposer is installed"
        ))
    })?;
    let template = catalog.load(&template_sha)?.ok_or_else(|| {
        atm_error::atm_mailbox_read_failed(format!(
            "decomposed message_id {message_label} template_sha {template_sha} is missing; re-register the same template SHA"
        ))
    })?;
    let rendered = render_decomposed(composer, &template, &decomposed.vars).map_err(|error| {
        let message = format!(
            "decomposed message_id {message_label} template_sha {template_sha}: {}",
            error.fields().message
        );
        error.with_message(message)
    })?;
    let mut envelope = envelope.clone();
    envelope.text = rendered.text;
    envelope.summary = Some(rendered_prefix(&envelope.text));
    Ok(envelope)
}

fn rendered_prefix(text: &str) -> String {
    text.chars().take(160).collect()
}

#[cfg(test)]
mod tests {
    use atm_storage::{TemplateFrontmatter, TemplateSha};
    use sc_error::Error;
    use serde_json::{Map, Value};

    use super::{render_decomposed, rendered_prefix};
    use crate::boundary::sealed;
    use crate::boundary::{
        RenderedBody, TemplateComposer, TemplateInspection, TemplateRoot, TemplateSource,
    };

    struct FixtureComposer {
        includes: bool,
    }

    impl sealed::Sealed for FixtureComposer {}

    impl TemplateComposer for FixtureComposer {
        fn inspect(&self, _source: &TemplateSource) -> Result<TemplateInspection, Error> {
            Ok(TemplateInspection {
                sha: TemplateSha::new("a".repeat(64)).expect("fixture SHA"),
                frontmatter: TemplateFrontmatter::default(),
                include_references: Vec::new(),
                output_format: atm_storage::TemplateOutputFormat::Text,
            })
        }

        fn render_within_root(
            &self,
            _template: &TemplateSource,
            _vars: &Map<String, Value>,
            _root: &TemplateRoot,
        ) -> Result<RenderedBody, Error> {
            unreachable!("render-on-read never uses a loader-backed operation")
        }

        fn render_without_includes(
            &self,
            source: &TemplateSource,
            vars: &Map<String, Value>,
        ) -> Result<RenderedBody, Error> {
            if source.raw_file_bytes == b"{{ missing }}" {
                return Err(atm_error::template_variable_resolution_failed(
                    "undeclared variable missing",
                ));
            }
            if self.includes {
                return Err(atm_error::template_include_unresolved(
                    "template include could not be resolved within its declared root",
                )
                .with_source(("include escaped declared root").to_string()));
            }
            Ok(RenderedBody {
                text: vars.get("ATM_TEAM").and_then(Value::as_str).map_or_else(
                    || "stable rendered body".to_string(),
                    |team| format!("team={team}"),
                ),
            })
        }
    }

    fn template() -> atm_storage::StoredTemplate {
        atm_storage::StoredTemplate {
            sha: TemplateSha::new("a".repeat(64)).expect("fixture SHA"),
            template_type: None,
            template_name: None,
            content_bytes: b"stable source".to_vec(),
            content_text: "stable source".to_string(),
            output_format: Some(atm_storage::TemplateOutputFormat::Text),
            frontmatter: TemplateFrontmatter::default(),
            first_seen: atm_storage::TemplateFirstSeen::new(
                crate::types::IsoTimestamp::now(),
                "test",
            )
            .expect("first seen"),
        }
    }

    #[test]
    fn rendered_prefix_is_character_bounded() {
        assert_eq!(rendered_prefix(&"é".repeat(161)).chars().count(), 160);
    }

    #[test]
    fn decomposed_render_is_stable_and_uses_the_no_include_port() {
        let vars = atm_storage::MergedVarsJson::from_merged_object(Map::from_iter([(
            "name".to_string(),
            Value::String("cipher".to_string()),
        )]));
        let composer = FixtureComposer { includes: false };
        let template = template();
        let first = render_decomposed(&composer, &template, &vars).expect("render");
        let second = render_decomposed(&composer, &template, &vars).expect("repeat render");
        assert_eq!(first, second);
        assert_eq!(first.text, "stable rendered body");
    }

    #[test]
    fn include_rejection_keeps_the_typed_error_and_adapter_cause() {
        let composer = FixtureComposer { includes: true };
        let error = render_decomposed(
            &composer,
            &template(),
            &atm_storage::MergedVarsJson::default(),
        )
        .expect_err("include-bearing stored source");
        assert!(error.is(atm_error::TEMPLATE_INCLUDE_UNRESOLVED));
        assert!(error.fields().message.starts_with("stored template "));
        assert_eq!(
            atm_error::ErrorWire::of(&error).cause.as_deref(),
            Some("include escaped declared root")
        );
    }

    #[test]
    fn legacy_catalog_row_is_not_claimed_as_checked_render_compatible() {
        let mut legacy = template();
        legacy.output_format = None;

        let error = render_decomposed(
            &FixtureComposer { includes: false },
            &legacy,
            &atm_storage::MergedVarsJson::default(),
        )
        .expect_err("legacy rows must be re-registered before checked rendering");

        assert!(error.fields().message.contains("legacy/unverified"));
    }

    #[test]
    fn legacy_row_with_undeclared_variable_returns_typed_error_with_template_name() {
        let composer = FixtureComposer { includes: false };
        let mut stored = template();
        stored.template_name = Some("legacy-template".to_owned());
        stored.content_bytes = b"{{ missing }}".to_vec();
        stored.content_text = "{{ missing }}".to_owned();

        let error = render_decomposed(&composer, &stored, &atm_storage::MergedVarsJson::default())
            .expect_err("undeclared variable in legacy row must fail closed");

        assert!(error.is(atm_error::TEMPLATE_VARIABLE_RESOLUTION_FAILED));
        assert!(error.fields().message.contains("missing"));
        assert!(error.fields().message.contains("legacy-template"));
        assert_eq!(
            atm_error::render(&error).matches("legacy-template").count(),
            1
        );
        assert!(!atm_error::render(&error).contains("stored-template"));
    }

    #[test]
    fn an15_differential_probe_render_on_read_uses_only_captured_variables() {
        let _ambient = crate::test_support::EnvGuard::set_raw("ATM_TEAM", "ambient-wrong-team");
        let composer = FixtureComposer { includes: false };
        let stored = template();

        for case_index in 0..100 {
            let (captured, shape) = match case_index % 5 {
                0 => (format!("catalog-team-{case_index}"), "plain"),
                1 => (format!("catalog-team-{case_index}-🙂"), "unicode"),
                2 => (format!("catalog team {case_index}"), "whitespace"),
                3 => (format!("catalog-team-{case_index}-\\\"quote"), "quoted"),
                _ => (format!("catalog-team-{case_index}\\nnext"), "multiline"),
            };
            eprintln!("AN15_CASE_SHAPE={shape}");
            let vars = atm_storage::MergedVarsJson::from_merged_object(Map::from_iter([(
                "ATM_TEAM".to_owned(),
                Value::String(captured.clone()),
            )]));
            let rendered =
                render_decomposed(&composer, &stored, &vars).expect("pure stored render");
            assert_eq!(rendered.text, format!("team={captured}"));
        }
    }
}
