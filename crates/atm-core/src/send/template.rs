//! Core-owned templated-send composition.
//!
//! The CLI only captures caller input. This module owns the deterministic
//! merge and renderer-port invocation.

use serde_json::{Map, Value};

use crate::boundary::{RenderedBody, TemplateComposer, TemplateRoot, TemplateSource};
use sc_error::Error;

use super::TemplateSendSource;

/// Fully resolved template variables. Environment values have already been
/// captured by the CLI, so this stays reproducible after the HTTP hop.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MergedVars(Map<String, Value>);

impl MergedVars {
    #[must_use]
    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn into_storage_json(self) -> atm_storage::MergedVarsJson {
        atm_storage::MergedVarsJson::from_merged_object(self.0)
    }
}

/// Output required by the routing/persistence step after verification.
#[derive(Debug, Clone)]
pub(crate) struct VerifiedTemplateSend {
    pub source: TemplateSource,
    pub inspection: crate::boundary::TemplateInspection,
    pub vars: MergedVars,
    pub rendered: RenderedBody,
}

/// The four-cell Decision 5 matrix in one auditable predicate. A direct peer
/// destination denotes the cross-host cells; team inequality denotes the
/// foreign-team cells. Either condition forces a rendered ordinary row.
#[must_use]
pub(super) fn requires_plain_template_fallback(
    inspection: &crate::boundary::TemplateInspection,
    caller_team: &crate::types::TeamName,
    recipient_team: &crate::types::TeamName,
    is_direct_peer_destination: bool,
) -> bool {
    !inspection.include_references.is_empty()
        || caller_team != recipient_team
        || is_direct_peer_destination
}

pub(super) fn verify_template_send(
    composer: &dyn TemplateComposer,
    request: &TemplateSendSource,
    max_message_bytes: usize,
) -> Result<VerifiedTemplateSend, Error> {
    let source = TemplateSource::file_backed(
        request.raw_file_bytes.clone(),
        request.canonical_template_path.clone(),
    );
    let inspection = composer.inspect(&source)?;
    let vars = resolve_merged_vars(&inspection.frontmatter, request);
    let root = TemplateRoot {
        canonical_path: request.canonical_template_root.clone(),
    };
    let template_name = request.canonical_template_path.file_name().map_or_else(
        || "<unknown>".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    // A loader-constrained render is mandatory even for the include fallback:
    // it proves each dependency is in-root before returning the plain body.
    let rendered = composer
        .render_within_root(&source, vars.as_map(), &root)
        .map_err(|error| {
            let message = format!("template {template_name}: {}", error.fields().message);
            error.with_message(message)
        })?;
    let rendered = RenderedBody {
        text: super::input::validate_message_text_with_limit(rendered.text, max_message_bytes)?,
    };
    Ok(VerifiedTemplateSend {
        source,
        inspection,
        vars,
        rendered,
    })
}

/// Applies the documented immutable precedence at the core composition seam.
pub fn resolve_merged_vars(
    frontmatter: &atm_storage::TemplateFrontmatter,
    request: &TemplateSendSource,
) -> MergedVars {
    let mut merged = frontmatter.defaults.clone();
    merged.extend(request.input_defaults.clone());
    merged.extend(request.environment_values.clone());
    merged.extend(request.var_file_values.clone());
    merged.extend(request.explicit_values.clone());
    MergedVars(merged)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Map, Value, json};

    use super::{requires_plain_template_fallback, resolve_merged_vars, verify_template_send};
    use crate::boundary::sealed;
    use crate::boundary::{
        RenderedBody, TemplateComposer, TemplateInspection, TemplateRoot, TemplateSource,
    };
    use crate::send::{TemplateSendSource, input};
    use sc_error::Error;

    struct FixtureComposer {
        inspection: TemplateInspection,
        inspection_error: Option<Error>,
        render_result: Result<RenderedBody, Error>,
        renders: AtomicUsize,
    }

    impl sealed::Sealed for FixtureComposer {}

    impl TemplateComposer for FixtureComposer {
        fn inspect(&self, _source: &TemplateSource) -> Result<TemplateInspection, Error> {
            if let Some(error) = &self.inspection_error {
                return Err(error.clone());
            }
            Ok(self.inspection.clone())
        }

        fn render_within_root(
            &self,
            _template: &TemplateSource,
            _vars: &Map<String, Value>,
            _root: &TemplateRoot,
        ) -> Result<RenderedBody, Error> {
            self.renders.fetch_add(1, Ordering::Relaxed);
            self.render_result.clone()
        }

        fn render_without_includes(
            &self,
            _source: &TemplateSource,
            _vars: &Map<String, Value>,
        ) -> Result<RenderedBody, Error> {
            unreachable!("AN.3 verification uses the confined render seam")
        }
    }

    fn variable(name: &str) -> atm_storage::TemplateVariableName {
        atm_storage::TemplateVariableName::new(name).expect("fixture variable")
    }

    fn source() -> TemplateSendSource {
        TemplateSendSource {
            canonical_template_path: "template.j2".into(),
            canonical_template_root: ".".into(),
            raw_file_bytes: b"hello".to_vec(),
            input_defaults: Map::from_iter([(String::from("name"), json!("input"))]),
            var_file_values: Map::from_iter([(String::from("name"), json!("file"))]),
            explicit_values: Map::from_iter([(String::from("name"), json!("flag"))]),
            environment_values: Map::from_iter([
                (String::from("name"), json!("environment")),
                (String::from("region"), json!("captured")),
            ]),
        }
    }

    #[test]
    fn merge_precedence_is_explicit_over_file_environment_input_and_frontmatter_defaults() {
        let frontmatter = atm_storage::TemplateFrontmatter {
            required_variables: vec![variable("name"), variable("region")],
            defaults: Map::from_iter([
                (String::from("name"), json!("default")),
                (String::from("region"), json!("default-region")),
            ]),
            metadata: Map::new(),
            ..atm_storage::TemplateFrontmatter::default()
        };
        let merged = resolve_merged_vars(&frontmatter, &source());
        assert_eq!(merged.as_map().get("name"), Some(&json!("flag")));
        assert_eq!(merged.as_map().get("region"), Some(&json!("captured")));
    }

    #[test]
    fn var_file_values_override_environment_values_without_an_explicit_value() {
        let mut request = source();
        request.explicit_values.remove("name");

        let merged = resolve_merged_vars(&atm_storage::TemplateFrontmatter::default(), &request);

        assert_eq!(merged.as_map().get("name"), Some(&json!("file")));
    }

    #[test]
    fn input_defaults_override_frontmatter_defaults_when_no_higher_source_provides_a_value() {
        let frontmatter = atm_storage::TemplateFrontmatter {
            required_variables: vec![variable("priority")],
            defaults: Map::from_iter([(String::from("priority"), json!("frontmatter"))]),
            metadata: Map::new(),
            ..atm_storage::TemplateFrontmatter::default()
        };
        let mut request = source();
        request
            .input_defaults
            .insert("priority".to_string(), json!("input"));

        let merged = resolve_merged_vars(&frontmatter, &request);

        assert_eq!(merged.as_map().get("priority"), Some(&json!("input")));
    }

    #[test]
    fn an15_shape_probe_captures_environment_values_without_consulting_process_environment() {
        // The CLI is responsible for capturing any approved environment input
        // into `environment_values`. Admission and every later read are pure
        // with respect to the ambient process environment.
        let _ambient = crate::test_support::EnvGuard::set_raw("ATM_TEAM", "ambient-wrong-team");
        let frontmatter = atm_storage::TemplateFrontmatter {
            required_variables: vec![variable("ATM_TEAM")],
            ..atm_storage::TemplateFrontmatter::default()
        };

        for case_index in 0..100 {
            let (captured, shape) = match case_index % 5 {
                0 => (format!("captured-team-{case_index}"), "plain"),
                1 => (format!("captured-team-{case_index}-🙂"), "unicode"),
                2 => (format!("captured team {case_index}"), "whitespace"),
                3 => (format!("captured-team-{case_index}-\\\"quote"), "quoted"),
                _ => (format!("captured-team-{case_index}\\nnext"), "multiline"),
            };
            eprintln!("AN15_CASE_SHAPE={shape}");
            let mut request = source();
            request.environment_values =
                Map::from_iter([("ATM_TEAM".to_owned(), Value::String(captured.clone()))]);
            let merged = resolve_merged_vars(&frontmatter, &request);
            assert_eq!(
                merged.as_map().get("ATM_TEAM"),
                Some(&Value::String(captured))
            );
        }
    }

    #[test]
    fn verification_uses_confined_render_and_captures_the_merged_body() {
        let inspection = TemplateInspection {
            sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .expect("sha"),
            frontmatter: atm_storage::TemplateFrontmatter {
                required_variables: vec![variable("name")],
                defaults: Map::new(),
                metadata: Map::new(),
                ..atm_storage::TemplateFrontmatter::default()
            },
            include_references: Vec::new(),
            output_format: atm_storage::TemplateOutputFormat::Text,
        };
        let composer = FixtureComposer {
            inspection,
            inspection_error: None,
            render_result: Ok(RenderedBody {
                text: "verified body".to_owned(),
            }),
            renders: AtomicUsize::new(0),
        };

        let verified =
            verify_template_send(&composer, &source(), input::default_message_max_bytes())
                .expect("verification");

        assert_eq!(verified.rendered.text, "verified body");
        assert_eq!(composer.renders.load(Ordering::Relaxed), 1);
        assert_eq!(verified.vars.as_map().get("name"), Some(&json!("flag")));
    }

    #[test]
    fn verification_preserves_the_adapter_inspection_error_code() {
        let inspection = TemplateInspection {
            sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .expect("sha"),
            frontmatter: atm_storage::TemplateFrontmatter::default(),
            include_references: Vec::new(),
            output_format: atm_storage::TemplateOutputFormat::Text,
        };
        let inspection_error = atm_error::from_code_with_defaults(
            atm_error::TEMPLATE_INSPECTION_PARSE_FAILED,
            "template inspection parser rejected body syntax",
        );
        let composer = FixtureComposer {
            inspection,
            inspection_error: Some(inspection_error.clone()),
            render_result: Ok(RenderedBody {
                text: "unreachable".to_owned(),
            }),
            renders: AtomicUsize::new(0),
        };

        let error = verify_template_send(&composer, &source(), input::default_message_max_bytes())
            .expect_err("inspection errors must fail before render");

        assert_eq!(
            atm_error::ErrorWire::of(&error),
            atm_error::ErrorWire::of(&inspection_error)
        );
        assert_eq!(composer.renders.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn variable_verification_failure_keeps_its_code_and_gets_one_template_context() {
        let inspection = TemplateInspection {
            sha: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
                .parse()
                .expect("sha"),
            frontmatter: atm_storage::TemplateFrontmatter::default(),
            include_references: Vec::new(),
            output_format: atm_storage::TemplateOutputFormat::Text,
        };
        let named = atm_error::template_variable_resolution_failed(
            "ERR_VAL_UNBOUND_VARIABLE: unbound variable: missing",
        );
        let composer = FixtureComposer {
            inspection,
            inspection_error: None,
            render_result: Err(named.clone()),
            renders: AtomicUsize::new(0),
        };

        let error = verify_template_send(&composer, &source(), input::default_message_max_bytes())
            .expect_err("an unbound variable must fail the send");

        assert!(error.is(atm_error::TEMPLATE_VARIABLE_RESOLUTION_FAILED));
        assert!(atm_error::render(&error).contains("missing"));
        assert_eq!(
            atm_error::render(&error)
                .matches("template template.j2")
                .count(),
            1
        );
    }

    #[test]
    fn include_render_failure_is_mapped_to_the_closed_containment_error() {
        let inspection = TemplateInspection {
            sha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                .parse()
                .expect("sha"),
            frontmatter: atm_storage::TemplateFrontmatter::default(),
            include_references: vec![crate::boundary::TemplateReference {
                directive: crate::boundary::TemplateReferenceKind::Include,
                source_span: crate::boundary::SourceSpan {
                    byte_start: 0,
                    byte_end: 1,
                },
            }],
            output_format: atm_storage::TemplateOutputFormat::Text,
        };
        let composer = FixtureComposer {
            inspection,
            inspection_error: None,
            render_result: Err(atm_error::template_include_unresolved(
                "template include could not be resolved within its declared root",
            )
            .with_source(("include escaped declared root").to_string())),
            renders: AtomicUsize::new(0),
        };

        let error = verify_template_send(&composer, &source(), input::default_message_max_bytes())
            .expect_err("unresolved include fails closed");

        assert!(error.is(atm_error::TEMPLATE_INCLUDE_UNRESOLVED));
        assert_eq!(composer.renders.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn routing_matrix_decomposes_only_same_team_same_host_without_includes() {
        let inspection = TemplateInspection {
            sha: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
                .parse()
                .expect("sha"),
            frontmatter: atm_storage::TemplateFrontmatter::default(),
            include_references: Vec::new(),
            output_format: atm_storage::TemplateOutputFormat::Text,
        };
        let local_team = "local-team".parse().expect("team");
        let foreign_team = "foreign-team".parse().expect("team");

        assert!(!requires_plain_template_fallback(
            &inspection,
            &local_team,
            &local_team,
            false,
        ));
        assert!(requires_plain_template_fallback(
            &inspection,
            &local_team,
            &local_team,
            true,
        ));
        assert!(requires_plain_template_fallback(
            &inspection,
            &local_team,
            &foreign_team,
            false,
        ));
        assert!(requires_plain_template_fallback(
            &inspection,
            &local_team,
            &foreign_team,
            true,
        ));
    }
}
