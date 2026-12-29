#![forbid(unsafe_code)]
//! `sc-composer` implementation of ATM's template-composition port.
//!
//! The adapter depends on the crates.io `sc-composer` and `sc-sha` crates
//! with a 1.9.0 floor (`Cargo.lock` resolves the exact build) for
//! inspection, rendering, and root-confinement operations. ATM
//! translates their public results into its small storage DTOs; it does not
//! maintain a second parser, hash implementation, or fixture-backed
//! production path.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use atm_core::boundary::sealed;
use atm_core::boundary::{
    RenderedBody, SourceSpan, TemplateComposer, TemplateInspection, TemplateOutputFormat,
    TemplateReference, TemplateReferenceKind, TemplateRoot, TemplateSource,
};
use sc_composer::{
    ComposeError, ComposePolicy, ConfiningRoot, ExpandedTemplate, NoopObserver, OutputFormat,
    RenderCheckMeta, ResolveResult, TemplateDirectiveKind, UnknownVariablePolicy,
    check_rendered_output_with_meta, inspect_template_directives, parse_template_document,
};
use sc_error::Error;
use sc_sha::{HashInput, calculate_hash};
use serde_json::{Map, Value};

/// Production render, confinement, and inspection adapter.
///
/// Every production operation delegates to the upstream `sc-composer` and `sc-sha` crates:
/// `sc-sha` owns strict UTF-8/LF-normalized identity while `sc-composer` owns
/// frontmatter parsing, directive classification, rendering, and confinement.
#[derive(Clone, Default)]
pub struct ScComposeTemplateComposer {
    // [cass: helpful b-mr7cp6x0-ipdnhs] Test-only observability uses an atomic
    // counter so this cloneable adapter stays Send + Sync without a lock.
    root_render_calls: Arc<AtomicUsize>,
}

impl ScComposeTemplateComposer {
    /// Builds the production adapter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reports attempted loader-backed render operations for contract tests.
    pub fn root_render_calls(&self) -> usize {
        self.root_render_calls.load(Ordering::Relaxed)
    }
}

const fn to_sc_output_format(format: TemplateOutputFormat) -> OutputFormat {
    match format {
        TemplateOutputFormat::Text => OutputFormat::Text,
        TemplateOutputFormat::Json => OutputFormat::Json,
    }
}

const fn from_sc_output_format(format: OutputFormat) -> TemplateOutputFormat {
    match format {
        OutputFormat::Text => TemplateOutputFormat::Text,
        OutputFormat::Json => TemplateOutputFormat::Json,
    }
}

fn source_text(source: &TemplateSource) -> Result<&str, Error> {
    std::str::from_utf8(&source.raw_file_bytes).map_err(|_| atm_error::template_content_not_utf8())
}

fn template_load_error(cause: impl std::error::Error + Send + Sync + 'static) -> Error {
    atm_error::template_load_failed("template source could not be read").with_source(cause)
}

/// Names each failed variable without exposing the upstream absolute path.
/// ATM's public send and read boundaries add the durable template context.
fn validation_error(error: &ComposeError) -> Error {
    let diagnostics = error.detail::<sc_composer::ValidationDiagnostics>();
    let diagnostics = diagnostics.map_or(&[][..], |diagnostics| diagnostics.0.as_slice());
    let missing_required = diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == sc_composer::codes::ERR_VAL_MISSING_REQUIRED);
    let diagnostics = diagnostics
        .iter()
        .map(|diagnostic| format!("{}: {}", diagnostic.code.wire(), diagnostic.message))
        .collect::<Vec<_>>();
    if diagnostics.is_empty() {
        return validation_error_without_diagnostics();
    }
    let diagnostics = diagnostics.join("; ");
    if missing_required {
        atm_error::template_required_variable_missing(&diagnostics)
    } else {
        atm_error::template_variable_resolution_failed(diagnostics)
    }
}

fn validation_error_without_diagnostics() -> Error {
    atm_error::template_variable_resolution_failed(
        "sc-compose returned a validation failure without structured diagnostics",
    )
}

fn composition_error(error: ComposeError) -> Error {
    let class = error.class();
    if class == sc_composer::codes::INCLUDE || class == sc_composer::codes::RESOLVE {
        atm_error::template_include_unresolved_with_cause(error)
    } else if class == sc_composer::codes::VALIDATION {
        validation_error(&error)
    } else if class == sc_composer::codes::CONFIG {
        inspection_parse_error(error)
    } else {
        atm_error::template_render_verification_failed_with_cause(error)
    }
}

fn inspection_parse_error(cause: impl std::error::Error + Send + Sync + 'static) -> Error {
    atm_error::template_inspection_parse_failed(
        "template inspection parser rejected frontmatter or body/directive syntax",
    )
    .with_source(cause)
}

fn inspection_error(error: ComposeError) -> Error {
    let class = error.class();
    if class == sc_composer::codes::INCLUDE || class == sc_composer::codes::RESOLVE {
        atm_error::template_include_unresolved_with_cause(error)
    } else if class == sc_composer::codes::CONFIG {
        inspection_parse_error(error)
    } else {
        atm_error::template_render_verification_failed_with_cause(error)
    }
}

fn hash_api_error(cause: impl std::error::Error + Send + Sync + 'static) -> Error {
    atm_error::template_hash_api_failed(
        "template SHA/hash identity API failed to produce a valid identity",
    )
    .with_source(cause)
}

fn upstream_frontmatter(raw_file_bytes: &[u8]) -> Result<atm_storage::TemplateFrontmatter, Error> {
    let source =
        std::str::from_utf8(raw_file_bytes).map_err(|_| atm_error::template_content_not_utf8())?;
    let document = parse_template_document(source).map_err(inspection_error)?;
    let Some(frontmatter) = document.frontmatter() else {
        return Ok(atm_storage::TemplateFrontmatter::default());
    };
    let required_variables = frontmatter
        .required_variables()
        .iter()
        .map(|name| atm_storage::TemplateVariableName::new(name.as_str()))
        .collect::<Result<Vec<_>, _>>()?;
    let defaults = frontmatter
        .defaults()
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.clone()))
        .collect();
    let metadata = frontmatter
        .metadata()
        .iter()
        .map(|(name, value)| {
            serde_json::to_value(value)
                .map(|value| (name.clone(), value))
                .map_err(inspection_parse_error)
        })
        .collect::<Result<_, _>>()?;
    Ok(atm_storage::TemplateFrontmatter {
        required_variables,
        defaults,
        metadata,
        ..atm_storage::TemplateFrontmatter::default()
    })
}

fn upstream_references(raw_file_bytes: &[u8]) -> Result<Vec<TemplateReference>, Error> {
    let references = inspect_template_directives(raw_file_bytes).map_err(inspection_error)?;
    Ok(references
        .into_iter()
        .map(|reference| {
            let directive = match reference.directive {
                TemplateDirectiveKind::Include => TemplateReferenceKind::Include,
                TemplateDirectiveKind::Import => TemplateReferenceKind::Import,
                TemplateDirectiveKind::FromImport => TemplateReferenceKind::FromImport,
            };
            TemplateReference {
                directive,
                source_span: SourceSpan {
                    byte_start: reference.source_span.byte_start,
                    byte_end: reference.source_span.byte_end,
                },
            }
        })
        .collect())
}

fn inspect_raw_file(
    raw_file_bytes: &[u8],
    output_format: TemplateOutputFormat,
) -> Result<TemplateInspection, Error> {
    let sha = calculate_hash(HashInput::TextFileBytes {
        utf8_file_bytes: raw_file_bytes,
    })
    .map_err(|_| atm_error::template_content_not_utf8())?
    .template()
    .to_hex();
    Ok(TemplateInspection {
        sha: atm_storage::TemplateSha::new(sha).map_err(hash_api_error)?,
        frontmatter: upstream_frontmatter(raw_file_bytes)?,
        include_references: upstream_references(raw_file_bytes)?,
        output_format,
    })
}

/// Reject a source file that changed after ATM captured its immutable
/// admission bytes. Both confined render entry points share this check.
fn verify_unchanged(source_path: &Path, expected: &[u8]) -> Result<(), Error> {
    let actual = std::fs::read(source_path).map_err(template_load_error)?;
    if actual == expected {
        return Ok(());
    }
    Err(atm_error::template_render_verification_failed_with_cause(
        format!(
            "template source changed after it was loaded: '{}' no longer matches the verified raw bytes",
            source_path.display()
        ),
    ))
}

/// The one render policy every ATM render path uses: a referenced variable
/// that is undeclared or has no value is an error, exactly as
/// `sc-compose render --strict`. Extra caller variables stay ignored. No
/// caller can loosen it; the only input is the confining root.
fn strict_policy(root: &TemplateRoot) -> ComposePolicy {
    ComposePolicy {
        strict_undeclared_variables: true,
        unknown_variable_policy: UnknownVariablePolicy::Ignore,
        unbound_variable_policy: Some(UnknownVariablePolicy::Error),
        allowed_roots: vec![ConfiningRoot::from_path_buf(root.canonical_path.clone())],
        max_include_depth: sc_composer::IncludeDepth::new(32),
        resolver_policy: sc_composer::ResolverPolicy::default(),
        passes: Vec::new(),
        json_escape_mode: None,
    }
}

fn compose_request(
    template_path: &Path,
    vars: &Map<String, Value>,
    root: &TemplateRoot,
) -> Result<sc_composer::ComposeRequest, Error> {
    let vars_input = vars
        .iter()
        .map(|(name, value)| {
            let name = sc_composer::VariableName::new(name.clone()).map_err(|error| {
                atm_error::template_variable_resolution_failed(format!(
                    "invalid template variable '{name}': {error}"
                ))
            })?;
            Ok((name, value.clone()))
        })
        .collect::<Result<std::collections::BTreeMap<_, _>, Error>>()?;
    Ok(sc_composer::ComposeRequest {
        runtime: None,
        mode: sc_composer::ComposeMode::File {
            template_path: template_path.to_path_buf(),
        },
        root: ConfiningRoot::from_path_buf(root.canonical_path.clone()),
        vars_input,
        vars_env: std::collections::BTreeMap::new(),
        vars_defaults: std::collections::BTreeMap::new(),
        // ATM's template-send contract contains only the rendered template
        // body and captured variables. Guidance and user-prompt blocks are
        // higher-level sc-composer features, so they must not be invented or
        // appended by this adapter.
        guidance_block: None,
        user_prompt: None,
        policy: strict_policy(root),
    })
}

/// The only ATM production checked-emission seam.  The checker consumes
/// the complete body, so invalid JSON can never reach a send or read path.
fn checked_body(
    text: &str,
    format: TemplateOutputFormat,
    template_path: &Path,
    failing_pass: Option<u8>,
) -> Result<RenderedBody, Error> {
    let format = to_sc_output_format(format);
    let meta = RenderCheckMeta::for_template_with_format(template_path, format);
    check_rendered_output_with_meta(meta, text)
        .map(|checked| RenderedBody {
            text: checked.body().to_owned(),
        })
        .map_err(|error| {
            let error = error.with_failing_pass(failing_pass);
            let cause = failing_pass.map_or_else(
                || error.to_string(),
                |pass| format!("{error}; final output rejected after render pass {pass}"),
            );
            match format {
                OutputFormat::Json => atm_error::template_json_escape_migration_required(cause),
                OutputFormat::Text => {
                    atm_error::template_render_verification_failed_with_cause(cause)
                }
            }
        })
}

impl sealed::Sealed for ScComposeTemplateComposer {}

impl TemplateComposer for ScComposeTemplateComposer {
    fn inspect(&self, source: &TemplateSource) -> Result<TemplateInspection, Error> {
        let canonical_path = source.canonical_file_path.as_deref().ok_or_else(|| {
            atm_error::template_classification_invalid(
                "template inspection requires a canonical source-file path; stored templates retain their admission classification",
            )
        })?;
        // This is the sole format classification site. Core and storage only
        // carry the small ATM-owned enum persisted with the immutable row.
        inspect_raw_file(
            &source.raw_file_bytes,
            from_sc_output_format(OutputFormat::from_template_path(canonical_path)),
        )
    }

    fn render_within_root(
        &self,
        template: &TemplateSource,
        vars: &Map<String, Value>,
        root: &TemplateRoot,
    ) -> Result<RenderedBody, Error> {
        self.root_render_calls.fetch_add(1, Ordering::Relaxed);
        let source_path = template.canonical_file_path.as_deref().ok_or_else(|| {
            atm_error::template_classification_invalid(
                "root-constrained rendering requires a canonical source-file path; stored templates must render without includes",
            )
        })?;
        verify_unchanged(source_path, &template.raw_file_bytes)?;
        let request = compose_request(source_path, vars, root)?;
        let result = sc_composer::compose(&request).map_err(composition_error)?;
        checked_body(
            &result.rendered_text,
            from_sc_output_format(OutputFormat::from_template_path(source_path)),
            source_path,
            result.failing_pass,
        )
    }

    fn render_without_includes(
        &self,
        source: &TemplateSource,
        vars: &Map<String, Value>,
    ) -> Result<RenderedBody, Error> {
        let output_format = source.output_format.ok_or_else(|| {
            atm_error::atm_mailbox_read_failed(
                "stored template has legacy/unverified output_format; re-register the source through the current adapter before claiming checked-render compatibility",
            )
        })?;
        if !upstream_references(&source.raw_file_bytes)?.is_empty() {
            return Err(atm_error::decomposed_template_include_forbidden());
        }
        let source_text = source_text(source)?;
        let parsed = parse_template_document(source_text).map_err(inspection_error)?;
        // A stored template has no file: it composes under a virtual path
        // with no includes, through the same strict policy as a file render.
        let path = PathBuf::from(match output_format {
            TemplateOutputFormat::Text => "stored-template.txt",
            TemplateOutputFormat::Json => "stored-template.json",
        });
        let root = TemplateRoot {
            canonical_path: PathBuf::from("."),
        };
        let request = compose_request(&path, vars, &root)?;
        let expanded = ExpandedTemplate {
            text: parsed.body().to_owned(),
            resolved_files: vec![path.clone()],
            frontmatters: vec![(path.clone(), parsed.passes().to_vec())],
            include_chains: BTreeMap::from([(path.clone(), Vec::new())]),
            source_texts: BTreeMap::from([(path.clone(), source_text.to_owned())]),
            composition_fingerprint: None,
        };
        let resolved = ResolveResult {
            resolved_path: path.clone(),
            attempted_paths: vec![path.clone()],
            ambiguity_candidates: Vec::new(),
        };
        let result = sc_composer::compose_with_observer_and_expanded(
            &request,
            &mut NoopObserver,
            resolved,
            expanded,
        )
        .map_err(composition_error)?;
        checked_body(
            &result.rendered_text,
            output_format,
            &path,
            result.failing_pass,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    use atm_core::boundary::{
        TemplateComposer, TemplateOutputFormat, TemplateReferenceKind, TemplateRoot, TemplateSource,
    };
    use base64::Engine as _;
    use sc_composer::ConfiningRoot;
    use serde_json::{Map, Value, json};

    use super::{ScComposeTemplateComposer, UnknownVariablePolicy};

    const TEST_TEAM: &str = "atm-template-fixture";

    fn source() -> TemplateSource {
        TemplateSource::stored(
            b"{% include 'child.j2' %}".to_vec(),
            Some(TemplateOutputFormat::Text),
        )
    }

    #[test]
    fn strict_policy_sets_variable_handling_and_confinement_explicitly() {
        let root = temporary_root("strict-policy");
        let policy = super::strict_policy(&TemplateRoot {
            canonical_path: root.clone(),
        });

        assert!(policy.strict_undeclared_variables);
        assert_eq!(
            policy.unknown_variable_policy,
            UnknownVariablePolicy::Ignore
        );
        assert_eq!(
            policy.unbound_variable_policy,
            Some(UnknownVariablePolicy::Error)
        );
        assert_eq!(policy.allowed_roots.len(), 1);
        fs::remove_dir_all(&root).expect("remove isolated policy root");
    }

    #[test]
    fn upstream_error_classes_map_to_atm_codes() {
        let cases = [
            (
                sc_composer::codes::ERR_INCLUDE_NOT_FOUND,
                atm_error::TEMPLATE_INCLUDE_UNRESOLVED,
            ),
            (
                sc_composer::codes::ERR_RESOLVE_NOT_FOUND,
                atm_error::TEMPLATE_INCLUDE_UNRESOLVED,
            ),
            (
                sc_composer::codes::ERR_VAL_EMPTY,
                atm_error::TEMPLATE_VARIABLE_RESOLUTION_FAILED,
            ),
            (
                sc_composer::codes::ERR_CONFIG_PARSE,
                atm_error::TEMPLATE_INSPECTION_PARSE_FAILED,
            ),
            (
                sc_composer::codes::ERR_RENDER_JSON_MALFORMED,
                atm_error::TEMPLATE_RENDER_VERIFICATION_FAILED,
            ),
        ];
        for (upstream, expected) in cases {
            let actual =
                super::composition_error(sc_error::Error::from_code(upstream, "upstream detail"));
            assert_eq!(actual.code(), expected, "upstream code {upstream}");
        }
    }

    #[test]
    fn invalid_variable_names_use_the_variable_resolution_code() {
        let vars = Map::from_iter([("bad name".to_owned(), Value::Null)]);
        let error = super::compose_request(
            Path::new("invalid-variable.md.j2"),
            &vars,
            &TemplateRoot {
                canonical_path: PathBuf::from("."),
            },
        )
        .expect_err("invalid variable names must fail");

        assert_eq!(error.code(), atm_error::TEMPLATE_VARIABLE_RESOLUTION_FAILED);
        assert!(error.message().contains("bad name"));
        assert!(atm_error::ErrorWire::of(&error).cause.is_none());
        assert!(error.fields().hints.join("; ").contains("provide values"));
    }

    #[test]
    fn empty_validation_diagnostics_use_a_path_safe_fallback() {
        let error = super::validation_error_without_diagnostics();

        assert_eq!(error.code(), atm_error::TEMPLATE_VARIABLE_RESOLUTION_FAILED);
        assert!(atm_error::ErrorWire::of(&error).cause.is_none());
        assert!(error.message().contains("without structured diagnostics"));
        assert!(
            !error
                .message()
                .contains(std::env::temp_dir().to_str().expect("temp path is UTF-8"))
        );
    }

    fn temporary_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("atm-template-{label}-{nonce}"));
        fs::create_dir_all(&root).expect("create isolated template root");
        root
    }

    /// Every render path fails closed on a referenced variable with no value
    /// without exposing an upstream template path.
    fn assert_rejects_missing(error: &sc_error::Error) {
        assert_eq!(error.code(), atm_error::TEMPLATE_REQUIRED_VARIABLE_MISSING);
        assert!(
            error.message().contains("missing"),
            "diagnostic must name the variable: {}",
            error.message()
        );
        assert!(
            !error
                .message()
                .contains(std::env::temp_dir().to_str().unwrap()),
            "diagnostic must not carry the absolute path: {}",
            error.message()
        );
    }

    fn strict_vars(with_missing: bool) -> Map<String, Value> {
        let mut vars = Map::new();
        vars.insert("name".to_owned(), Value::String("x".to_owned()));
        if with_missing {
            vars.insert("missing".to_owned(), Value::String("y".to_owned()));
        }
        vars
    }

    const STRICT_BODY: &str =
        "---\nrequired_variables:\n  - name\n  - missing\n---\nhello {{ name }} and {{ missing }}";

    #[test]
    fn file_render_paths_reject_an_unbound_variable_and_render_when_all_are_bound() {
        let root = temporary_root("strict-file");
        let path = root.join("strict.md.j2");
        fs::write(&path, STRICT_BODY).expect("write template");
        let canonical = fs::canonicalize(&path).expect("canonical template");
        let source = TemplateSource::file_backed(STRICT_BODY.as_bytes().to_vec(), canonical);
        let template_root = TemplateRoot {
            canonical_path: fs::canonicalize(&root).expect("canonical root"),
        };
        let composer = ScComposeTemplateComposer::new();

        let error = composer
            .render_within_root(&source, &strict_vars(false), &template_root)
            .expect_err("file render must reject an unbound variable");
        assert_eq!(error.code(), atm_error::TEMPLATE_REQUIRED_VARIABLE_MISSING);
        let error = composer
            .render_within_root(&source, &strict_vars(false), &template_root)
            .expect_err("render_within_root must reject an unbound variable");
        assert_rejects_missing(&error);

        for rendered in [
            composer.render_within_root(&source, &strict_vars(true), &template_root),
            composer.render_within_root(&source, &strict_vars(true), &template_root),
        ] {
            assert_eq!(rendered.expect("all variables bound").text, "hello x and y");
        }
        fs::remove_dir_all(&root).expect("remove isolated template root");
    }

    #[test]
    fn stored_render_rejects_an_unbound_variable_and_renders_when_all_are_bound() {
        let source = TemplateSource::stored(
            STRICT_BODY.as_bytes().to_vec(),
            Some(TemplateOutputFormat::Text),
        );
        let composer = ScComposeTemplateComposer::new();

        let error = composer
            .render_without_includes(&source, &strict_vars(false))
            .expect_err("stored render must reject an unbound variable");
        assert_rejects_missing(&error);
        let rendered = composer
            .render_without_includes(&source, &strict_vars(true))
            .expect("all variables bound");
        assert_eq!(rendered.text, "hello x and y");
    }

    #[test]
    fn stored_render_rejects_an_undeclared_variable() {
        let source = TemplateSource::stored(
            b"---\nrequired_variables: []\n---\nhello {{ missing }}".to_vec(),
            Some(TemplateOutputFormat::Text),
        );
        let error = ScComposeTemplateComposer::new()
            .render_without_includes(&source, &Map::new())
            .expect_err("stored rows with undeclared variables must fail closed");

        assert_eq!(error.code(), atm_error::TEMPLATE_VARIABLE_RESOLUTION_FAILED);
    }

    #[test]
    fn template_without_front_matter_is_rejected_even_with_every_variable_supplied() {
        let root = temporary_root("no-frontmatter");
        let path = root.join("bare.md.j2");
        fs::write(&path, "hello {{ name }}").expect("write template");
        let source = TemplateSource::file_backed(
            b"hello {{ name }}".to_vec(),
            fs::canonicalize(&path).expect("canonical template"),
        );
        let template_root = TemplateRoot {
            canonical_path: fs::canonicalize(&root).expect("canonical root"),
        };
        let composer = ScComposeTemplateComposer::new();

        let error = composer
            .render_within_root(&source, &strict_vars(true), &template_root)
            .expect_err("a template that declares nothing must be rejected");
        assert_eq!(error.code(), atm_error::TEMPLATE_VARIABLE_RESOLUTION_FAILED);
        assert!(
            error.message().contains("name"),
            "diagnostic must name the undeclared variable: {}",
            error.message()
        );
        let stored = TemplateSource::stored(
            b"hello {{ name }}".to_vec(),
            Some(TemplateOutputFormat::Text),
        );
        let error = composer
            .render_without_includes(&stored, &strict_vars(true))
            .expect_err("a stored template that declares nothing must be rejected");
        assert!(error.message().contains("name"), "{}", error.message());
        fs::remove_dir_all(&root).expect("remove isolated template root");
    }

    #[test]
    fn template_declaring_every_variable_renders_unchanged() {
        let root = temporary_root("declared-frontmatter");
        let body = "---\nrequired_variables:\n  - name\n  - missing\n---\nhello {{ name }} and {{ missing }}";
        let path = root.join("declared.md.j2");
        fs::write(&path, body).expect("write template");
        let source = TemplateSource::file_backed(
            body.as_bytes().to_vec(),
            fs::canonicalize(&path).expect("canonical template"),
        );
        let template_root = TemplateRoot {
            canonical_path: fs::canonicalize(&root).expect("canonical root"),
        };
        let rendered = ScComposeTemplateComposer::new()
            .render_within_root(&source, &strict_vars(true), &template_root)
            .expect("declared template renders");
        fs::remove_dir_all(&root).expect("remove isolated template root");
        assert_eq!(rendered.text, "hello x and y");
    }

    #[test]
    fn extra_caller_variables_are_still_ignored() {
        let source = TemplateSource::stored(
            b"---\nrequired_variables:\n  - name\n---\nhello {{ name }}".to_vec(),
            Some(TemplateOutputFormat::Text),
        );
        let mut vars = strict_vars(true);
        vars.insert("unused".to_owned(), Value::String("z".to_owned()));
        let rendered = ScComposeTemplateComposer::new()
            .render_without_includes(&source, &vars)
            .expect("extra variables stay ignored");
        assert_eq!(rendered.text, "hello x");
    }

    #[test]
    fn decomposed_render_rejects_upstream_inspected_dependencies_before_loader_use() {
        let source = source();
        let composer = ScComposeTemplateComposer::new();

        let error = composer
            .render_without_includes(&source, &Map::new())
            .expect_err("upstream inspection marks source as dependency-bearing");

        assert_eq!(
            error.code(),
            atm_error::DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN
        );
        assert_eq!(composer.root_render_calls(), 0);
    }

    #[test]
    fn decomposed_render_uses_upstream_parser_proof() {
        let source = TemplateSource::stored(
            b"---\nrequired_variables:\n  - name\n---\nhello {{ name }}".to_vec(),
            Some(TemplateOutputFormat::Text),
        );
        let composer = ScComposeTemplateComposer::new();

        let mut vars = Map::new();
        vars.insert("name".to_string(), Value::String("Rand".to_string()));
        let rendered = composer
            .render_without_includes(&source, &vars)
            .expect("registered dependency-free source renders");

        assert_eq!(rendered.text, "hello Rand");
        assert_eq!(composer.root_render_calls(), 0);
    }

    #[test]
    fn checked_emission_rejects_malformed_json_without_leaking_the_body() {
        let source = TemplateSource::stored(
            br#"{\"secret\": "#.to_vec(),
            Some(TemplateOutputFormat::Json),
        );
        let composer = ScComposeTemplateComposer::new();

        let error = composer
            .render_without_includes(&source, &Map::new())
            .expect_err("malformed JSON must not leave the adapter");
        assert_eq!(error.code(), atm_error::TEMPLATE_RENDER_VERIFICATION_FAILED);
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| !cause.contains("secret"))
        );
    }

    #[test]
    fn checked_emission_rejects_malformed_file_backed_json() {
        let root = temporary_root("checked-json");
        let template_path = root.join("payload.json.j2");
        fs::write(&template_path, br#"{\"secret\": "#).expect("write malformed JSON");
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let canonical_root = fs::canonicalize(&root).expect("canonical root");
        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &Map::new(),
                &TemplateRoot {
                    canonical_path: canonical_root,
                },
            )
            .expect_err("malformed JSON must not be emitted");
        fs::remove_dir_all(&root).expect("remove isolated template root");
        assert_eq!(error.code(), atm_error::TEMPLATE_RENDER_VERIFICATION_FAILED);
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| !cause.contains("secret"))
        );
    }

    #[test]
    fn checked_emission_rejects_malformed_json_from_native_compose() {
        let root = temporary_root("checked-compose-json");
        let template_path = root.join("payload.json.j2");
        fs::write(&template_path, br#"{\"secret\": "#).expect("write malformed JSON");
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let canonical_root = fs::canonicalize(&root).expect("canonical root");
        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &Map::new(),
                &TemplateRoot {
                    canonical_path: canonical_root,
                },
            )
            .expect_err("malformed JSON must not be emitted by compose");
        fs::remove_dir_all(&root).expect("remove isolated template root");
        assert_eq!(error.code(), atm_error::TEMPLATE_RENDER_VERIFICATION_FAILED);
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| !cause.contains("secret"))
        );
    }

    #[test]
    fn an15_boundary_probe_rejection_leaves_send_fallback_and_read_inputs_immutable() {
        let malformed = br#"{\"secret\": "#;

        // Template send and its rendered-fallback variant both invoke this
        // confined render before their persistence branches. A rejection has
        // no `RenderedBody` that any caller could persist, cache, or export.
        let root = temporary_root("checked-route-inputs");
        let template_path = root.join("payload.json.j2");
        fs::write(&template_path, malformed).expect("write malformed JSON");
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let source_before = source.clone();
        let vars = Map::from_iter([("name".to_owned(), Value::String("Rand".to_owned()))]);
        let vars_before = vars.clone();
        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &vars,
                &TemplateRoot {
                    canonical_path: fs::canonicalize(&root).expect("canonical root"),
                },
            )
            .expect_err("template send must reject malformed JSON before persistence");
        assert_eq!(source, source_before, "send source must remain immutable");
        assert_eq!(vars, vars_before, "send variables must remain immutable");
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| !cause.contains("secret"))
        );
        fs::remove_dir_all(&root).expect("remove isolated template root");

        // Render-on-read receives a stored source and captured variables. The
        // core read seam is pure and delegates these exact values to this
        // adapter's no-include port, so the adapter proves it cannot mutate
        // either value on rejection.
        let stored = TemplateSource::stored(malformed.to_vec(), Some(TemplateOutputFormat::Json));
        let stored_before = stored.clone();
        let merged_vars = vars_before;
        let merged_vars_before = merged_vars.clone();
        let composer = ScComposeTemplateComposer::new();
        let error = composer
            .render_without_includes(&stored, &merged_vars)
            .expect_err("decomposed read must reject malformed JSON without mutation");
        assert_eq!(
            stored, stored_before,
            "catalog source must remain immutable"
        );
        assert_eq!(
            merged_vars, merged_vars_before,
            "captured render variables must remain immutable"
        );
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| !cause.contains("secret"))
        );
    }

    #[test]
    fn an15_template_probe_regresses_historical_sc_compose_json_escape_migration() {
        let injected = r#"x\", \"injected\": true, \"y\": \"x"#;
        // These are the two exact placeholder forms changed by ATM's
        // historical sc-compose 1.4.x migration (95899a6f0 / PR #869). The
        // `auto` form is the repaired source; `legacy` preserves a valid
        // migration option for a deliberately manually quoted template.
        for (label, frontmatter, body) in [
            (
                "auto",
                "---\nrequired_variables:\n  - review_mode\n---\n",
                r#"{"review_mode": {{ review_mode }}}"#,
            ),
            (
                "legacy",
                "---\njson_escape_mode: legacy\nrequired_variables:\n  - review_mode\n---\n",
                r#"{"review_mode": "{{ review_mode }}"}"#,
            ),
        ] {
            let root = temporary_root(&format!("json-{label}-escape"));
            let template_path = root.join("payload.json.j2");
            fs::write(&template_path, format!("{frontmatter}{body}")).expect("write JSON template");
            let source = TemplateSource::file_backed(
                fs::read(&template_path).expect("read template"),
                fs::canonicalize(&template_path).expect("canonical template"),
            );
            let mut vars = Map::new();
            vars.insert("review_mode".to_owned(), Value::String(injected.to_owned()));
            let rendered = ScComposeTemplateComposer::new()
                .render_within_root(
                    &source,
                    &vars,
                    &TemplateRoot {
                        canonical_path: fs::canonicalize(&root).expect("canonical root"),
                    },
                )
                .expect("both upstream JSON escape modes must produce checked JSON");
            fs::remove_dir_all(&root).expect("remove isolated template root");

            let parsed: Value = serde_json::from_str(&rendered.text).expect("checked JSON body");
            assert_eq!(parsed["review_mode"], Value::String(injected.to_owned()));
            assert!(parsed.get("injected").is_none());
        }

        // A pre-1.4.x ATM JSON template did quote the placeholder manually.
        // It must fail closed under the 1.4.x default without a panic, raw
        // rendered content, or an opaque error that leaves a newly installed
        // agent unable to repair the source.
        let root = temporary_root("an15-historical-auto-escape");
        let template_path = root.join("rust-best-practices-assignment.json.j2");
        fs::write(
            &template_path,
            "---\nrequired_variables:\n  - review_mode\n---\n{\"review_mode\": \"{{ review_mode }}\"}",
        )
        .expect("write historical pre-1.4.x auto-escape template");
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read historical template"),
            fs::canonicalize(&template_path).expect("canonical historical template"),
        );
        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &Map::from_iter([("review_mode".to_owned(), Value::String(injected.to_owned()))]),
                &TemplateRoot {
                    canonical_path: fs::canonicalize(&root).expect("canonical root"),
                },
            )
            .expect_err("pre-1.4.x manually quoted template must fail closed");
        fs::remove_dir_all(&root).expect("remove isolated template root");

        assert_eq!(error.code(), atm_error::TEMPLATE_RENDER_VERIFICATION_FAILED);
        assert!(
            error
                .message()
                .contains("sc-compose automatic JSON escaping")
        );
        assert!(error.message().contains("json_escape_mode: legacy"));
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| !cause.contains(injected)),
            "raw rendered values must not leak through the preserved cause"
        );
        eprintln!(
            "AN15_DIAGNOSTIC legacy-json-escape code={} message={}",
            error.code(),
            error.message(),
        );
    }

    #[test]
    fn an15_template_probe_checked_json_is_deterministic_for_unicode_and_escape_vectors() {
        let root = temporary_root("an15-unicode-escape");
        let template_path = root.join("payload.json.j2");
        fs::write(&template_path, r#"{"value": {{ value }}}"#).expect("write JSON template");
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let root = TemplateRoot {
            canonical_path: fs::canonicalize(&root).expect("canonical root"),
        };
        let composer = ScComposeTemplateComposer::new();

        for case_index in 0..100 {
            let (value, shape) = match case_index % 5 {
                0 => (format!("case-{case_index}"), "plain"),
                1 => (format!("case-{case_index}-🙂-漢字"), "unicode"),
                2 => (format!("case {case_index} with spaces"), "whitespace"),
                3 => (format!("case-{case_index}-\\\"-quote"), "quoted"),
                _ => (format!("case-{case_index}-newline\\nnext"), "multiline"),
            };
            eprintln!("AN15_CASE_SHAPE={shape}");
            let vars = Map::from_iter([("value".to_owned(), Value::String(value.clone()))]);
            let rendered = composer
                .render_within_root(&source, &vars, &root)
                .expect("checked JSON must remain valid");
            assert_eq!(
                serde_json::from_str::<Value>(&rendered.text).expect("checked JSON")["value"],
                Value::String(value),
            );
        }
        fs::remove_dir_all(&root.canonical_path).expect("remove isolated template root");
    }

    #[test]
    fn an15_template_probe_composes_realistic_jinja_syntax_and_text_target_corpus() {
        let root = temporary_root("an15-realistic-syntax");
        let primary_path = root.join("workflow.txt.j2");
        fs::write(
            &primary_path,
            concat!(
                // sc-composer 1.7.0 counts macro names and parameters as
                // referenced variables, and every fail-closed render (this
                // adapter and `sc-compose render --unknown-var-mode error`)
                // rejects them as unbound. Declaring them as defaults is the
                // supported way to compose macros; the macros still shadow
                // these values inside the template.
                "---\nrequired_variables:\n  - enabled\n  - report.owner.name\n  - report.title\n  - report.rows\ndefaults:\n  label: \"\"\n  state: \"\"\n  value: \"\"\n---\n",
                "{% macro label(value) %}{{ value | trim | default(\"none\") }}{% endmacro %}\n",
                "{% macro state(value) %}{{ \"open\" if value else \"closed\" }}{% endmacro %}\n",
                "{% set deviations = report.rows | selectattr(\"verdict\", \"ne\", \"PASS\") | list -%}\n",
                "{{ report.owner.name }}|{{ state(enabled) }}|{{ label(report.title) }}|",
                "{% for row in deviations %}{{ row.get(\"id\", \"n/a\") }}{% if not loop.last %},{% endif %}{% endfor %}",
                "\n",
            ),
        )
        .expect("write realistic primary template");
        let source = TemplateSource::file_backed(
            fs::read(&primary_path).expect("read primary template"),
            fs::canonicalize(&primary_path).expect("canonical primary template"),
        );
        let template_root = TemplateRoot {
            canonical_path: fs::canonicalize(&root).expect("canonical template root"),
        };
        let composer = ScComposeTemplateComposer::new();

        for case_index in 0..100 {
            let vars = Map::from_iter([
                ("enabled".to_owned(), Value::Bool(case_index % 2 == 0)),
                (
                    "report".to_owned(),
                    json!({
                        "owner": {"name": format!("dev-{case_index}")},
                        "title": format!("  phase-an-{case_index}  "),
                        "rows": [
                            {"id": format!("PASS-{case_index}"), "verdict": "PASS"},
                            {"id": format!("FIX-{case_index}"), "verdict": "FAIL"},
                            {"id": format!("WARN-{case_index}"), "verdict": "WARN"}
                        ]
                    }),
                ),
            ]);
            let rendered = composer
                .render_within_root(&source, &vars, &template_root)
                .expect("realistic supported Jinja constructs must compose");
            let expected_state = if case_index % 2 == 0 {
                "open"
            } else {
                "closed"
            };
            assert!(
                rendered.text.contains(&format!(
                    "dev-{case_index}|{expected_state}|phase-an-{case_index}|FIX-{case_index},WARN-{case_index}"
                )),
                "case {case_index} rendered unexpected text: {}",
                rendered.text
            );
        }

        // Text targets stay deliberately format-neutral: ATM checks JSON only
        // for JSON paths, while common YAML/XML/HTML/code payloads are safely
        // rendered as text and retain their exact protocol characters.
        for (file_name, body, expected) in [
            (
                "workflow.yaml.j2",
                "---\nrequired_variables:\n  - title\n  - item\n---\ntitle: {{ title }}\r\nitems:\r\n  - {{ item }}\r",
                "title: an15",
            ),
            (
                "notice.xml.j2",
                "---\nrequired_variables:\n  - owner\n  - title\n---\n<notice owner=\"{{ owner }}\">{{ title }}</notice>",
                "<notice owner=\"dev\">an15</notice>",
            ),
            (
                "report.html.j2",
                "---\nrequired_variables:\n  - title\n  - item\n---\n<h1>{{ title }}</h1><p>{{ item }}</p>",
                "<h1>an15</h1>",
            ),
            (
                "handler.rs.j2",
                "---\nrequired_variables:\n  - title\n---\nconst TITLE: &str = \"{{ title }}\";\n",
                "const TITLE: &str = \"an15\";",
            ),
            (
                "bom.txt.j2",
                "\u{feff}---\nrequired_variables:\n  - title\n---\ntitle={{ title }}\n",
                "title=an15",
            ),
        ] {
            let path = root.join(file_name);
            fs::write(&path, body).expect("write text target template");
            let text_source = TemplateSource::file_backed(
                fs::read(&path).expect("read text target template"),
                fs::canonicalize(&path).expect("canonical text target template"),
            );
            let rendered = composer
                .render_within_root(
                    &text_source,
                    &Map::from_iter([
                        ("title".to_owned(), Value::String("an15".to_owned())),
                        (
                            "item".to_owned(),
                            Value::String("checked-emission".to_owned()),
                        ),
                        ("owner".to_owned(), Value::String("dev".to_owned())),
                    ]),
                    &template_root,
                )
                .expect("realistic text target must compose without a format-specific panic");
            assert!(
                rendered.text.contains(expected),
                "{file_name}: {}",
                rendered.text
            );
        }
        fs::remove_dir_all(&root).expect("remove isolated realistic syntax root");
    }

    #[test]
    fn an15_template_probe_reports_the_failing_second_render_pass() {
        let root = temporary_root("checked-multipass-json");
        let template_path = root.join("payload.json.j2");
        fs::write(
            &template_path,
            "---\npass: 2\nrequired_variables:\n  - late\n---\n---\npass: 1\nrequired_variables:\n  - late\n---\n{\"value\": \"{{{ late | safe }}}\"}",
        )
        .expect("write multipass JSON template");
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let mut vars = Map::new();
        vars.insert(
            "late".to_owned(),
            Value::String("unterminated\" value".to_owned()),
        );
        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &vars,
                &TemplateRoot {
                    canonical_path: fs::canonicalize(&root).expect("canonical root"),
                },
            )
            .expect_err("the checked final body must reject malformed second-pass JSON");
        fs::remove_dir_all(&root).expect("remove isolated template root");

        assert_eq!(error.code(), atm_error::TEMPLATE_RENDER_VERIFICATION_FAILED);
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| cause.contains("after render pass 2")),
            "the adapter must retain upstream pass provenance: {error}"
        );
    }

    #[test]
    fn inspection_uses_sc_sha_for_one_platform_independent_identity_for_lf_and_crlf() {
        let lf = b"hello\n".to_vec();
        let crlf = b"hello\r\n".to_vec();
        let composer = ScComposeTemplateComposer::new();

        assert_eq!(
            composer
                .inspect(&TemplateSource::file_backed(
                    lf.clone(),
                    "notice.txt.j2".into()
                ))
                .expect("LF upstream inspection")
                .sha,
            composer
                .inspect(&TemplateSource::file_backed(
                    crlf.clone(),
                    "notice.txt.j2".into()
                ))
                .expect("CRLF upstream inspection")
                .sha,
            "sc-sha preserves the upstream LF-normalized identity contract"
        );
    }

    #[test]
    fn inspection_uses_the_retained_dolt_sha_vectors_through_sc_sha() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../docs/plans/phase-an/fixtures/dolt-template-sha-vectors.json"
        ))
        .expect("retained SHA-vector fixture is valid JSON");
        let vectors = fixture["vectors"]
            .as_array()
            .expect("fixture contains vectors");
        let composer = ScComposeTemplateComposer::new();

        for vector in vectors {
            let name = vector["name"].as_str().expect("vector name");
            let raw = base64::engine::general_purpose::STANDARD
                .decode(
                    vector["raw_file_bytes_base64"]
                        .as_str()
                        .expect("base64 input"),
                )
                .expect("fixture base64 is valid");
            let expected_sha = vector["sha256"].as_str().expect("fixture SHA");
            let inspection = composer
                .inspect(&TemplateSource::file_backed(
                    raw,
                    format!("{name}.txt.j2").into(),
                ))
                .expect("public upstream inspection accepts retained vector");

            assert_eq!(inspection.sha.as_str(), expected_sha, "vector {name}");
        }
    }

    #[test]
    fn inspection_projects_public_frontmatter_and_directive_spans() {
        let raw = concat!(
            "---\n",
            "required_variables:\n",
            "  - assignee\n",
            "defaults:\n",
            "  priority: high\n",
            "metadata:\n",
            "  workflow: dev-start\n",
            "  tags:\n",
            "    - phase:an\n",
            "    - team:TEST_TEAM\n",
            "---\n",
            "{% include \"child.j2\" %}\n",
            "{% import \"macros.j2\" as macros %}\n",
            "{% from \"helpers.j2\" import helper %}\n",
            "{# {% include \"commented-out.j2\" %} #}\n",
        )
        .replace("team:TEST_TEAM", &format!("team:{TEST_TEAM}"));
        let inspection = ScComposeTemplateComposer::new()
            .inspect(&TemplateSource::file_backed(
                raw.as_bytes().to_vec(),
                "workflow.txt.j2".into(),
            ))
            .expect("public upstream inspection succeeds");

        assert_eq!(
            inspection
                .frontmatter
                .required_variables
                .iter()
                .map(atm_storage::TemplateVariableName::as_str)
                .collect::<Vec<_>>(),
            vec!["assignee"]
        );
        assert_eq!(inspection.frontmatter.defaults["priority"], json!("high"));
        assert_eq!(
            inspection.frontmatter.metadata["workflow"],
            json!("dev-start")
        );
        assert_eq!(
            inspection.frontmatter.metadata["tags"],
            json!(["phase:an", format!("team:{TEST_TEAM}")])
        );
        assert_eq!(
            inspection
                .include_references
                .iter()
                .map(|reference| reference.directive)
                .collect::<Vec<_>>(),
            vec![
                TemplateReferenceKind::Include,
                TemplateReferenceKind::Import,
                TemplateReferenceKind::FromImport,
            ]
        );
        assert_eq!(
            inspection
                .include_references
                .iter()
                .map(|reference| &raw
                    [reference.source_span.byte_start..reference.source_span.byte_end])
                .collect::<Vec<_>>(),
            vec![
                "{% include \"child.j2\" %}",
                "{% import \"macros.j2\" as macros %}",
                "{% from \"helpers.j2\" import helper %}",
            ],
            "the adapter retains parser-classified source spans and does not scan comments"
        );
    }

    #[test]
    fn inspection_fails_closed_for_non_utf8_source_bytes() {
        let error = ScComposeTemplateComposer::new()
            .inspect(&TemplateSource::file_backed(
                vec![0xff, b'{', b'%'],
                "invalid.txt.j2".into(),
            ))
            .expect_err("sc-sha input must remain strict UTF-8");

        assert_eq!(error.code(), atm_error::TEMPLATE_CONTENT_NOT_UTF8);
    }

    #[test]
    fn inspection_fails_closed_for_invalid_frontmatter() {
        let error = ScComposeTemplateComposer::new()
            .inspect(&TemplateSource::file_backed(
                b"---\nrequired_variables: [\n---\nconfidential body".to_vec(),
                "invalid-frontmatter.txt.j2".into(),
            ))
            .expect_err("upstream frontmatter parse failure must reject admission");

        assert_eq!(error.code(), atm_error::TEMPLATE_INSPECTION_PARSE_FAILED);
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| !cause.contains("confidential body")),
            "inspection failures must not expose template bodies"
        );
    }

    #[test]
    fn inspection_fails_closed_for_malformed_directive_syntax() {
        let error = ScComposeTemplateComposer::new()
            .inspect(&TemplateSource::file_backed(
                b"{% include \"child.j2\"".to_vec(),
                "invalid-directive.txt.j2".into(),
            ))
            .expect_err("parser-backed directive inspection must reject malformed Jinja");

        assert_eq!(error.code(), atm_error::TEMPLATE_INSPECTION_PARSE_FAILED);
    }

    #[test]
    fn inspection_fails_closed_for_plain_jinja_body_syntax() {
        let error = ScComposeTemplateComposer::new()
            .inspect(&TemplateSource::file_backed(
                b"hello {{ value".to_vec(),
                "invalid-body.txt.j2".into(),
            ))
            .expect_err("parser-backed body syntax inspection must reject malformed Jinja");

        assert_eq!(error.code(), atm_error::TEMPLATE_INSPECTION_PARSE_FAILED);
        assert!(error.message().contains("inspection parser"));
    }

    #[test]
    fn inspection_parse_and_hash_identity_failures_keep_distinct_codes_and_messages() {
        let parse_error = ScComposeTemplateComposer::new()
            .inspect(&TemplateSource::file_backed(
                b"hello {{ value".to_vec(),
                "invalid-body.txt.j2".into(),
            ))
            .expect_err("malformed Jinja must fail inspection");
        let hash_error = atm_storage::TemplateSha::new("not-a-sha")
            .map_err(super::hash_api_error)
            .expect_err("invalid storage identity must fail the hash adapter seam");

        assert_eq!(
            parse_error.code(),
            atm_error::TEMPLATE_INSPECTION_PARSE_FAILED
        );
        assert_eq!(hash_error.code(), atm_error::TEMPLATE_HASH_API_FAILED);
        assert_ne!(parse_error.code(), hash_error.code());
        assert_ne!(parse_error.message(), hash_error.message());
    }

    #[test]
    fn inspection_preserves_atm_workflow_identifier_validation() {
        let error = ScComposeTemplateComposer::new()
            .inspect(&TemplateSource::file_backed(
                b"---\nrequired_variables:\n  - task.owner\n---\nbody".to_vec(),
                "invalid-workflow-variable.txt.j2".into(),
            ))
            .expect_err("ATM workflow identifiers remain more constrained than upstream variables");

        assert_eq!(error.code(), atm_error::TEMPLATE_WORKFLOW_INVALID);
    }

    #[test]
    fn inspection_requires_the_file_admission_path() {
        let error = ScComposeTemplateComposer::new()
            .inspect(&TemplateSource::stored(
                b"body".to_vec(),
                Some(TemplateOutputFormat::Text),
            ))
            .expect_err("stored templates retain their approved classification");

        assert_eq!(error.code(), atm_error::TEMPLATE_CLASSIFICATION_INVALID);
    }

    #[test]
    fn inspection_uses_only_the_upstream_path_classifier_at_file_admission() {
        let raw = b"fixture".to_vec();
        let composer = ScComposeTemplateComposer::new();
        let json = composer
            .inspect(&TemplateSource::file_backed(
                raw.clone(),
                "task.json.j2".into(),
            ))
            .expect("json inspection");
        let text = composer
            .inspect(&TemplateSource::file_backed(raw, "task.md.j2".into()))
            .expect("text inspection");
        assert_eq!(json.output_format, TemplateOutputFormat::Json);
        assert_eq!(text.output_format, TemplateOutputFormat::Text);
    }

    #[test]
    fn production_adapter_expands_an_in_root_include_then_renders() {
        let root = temporary_root("in-root-include");
        let template_path = root.join("main.j2");
        fs::write(
            &template_path,
            "---\nrequired_variables:\n  - name\n---\n@<child.j2>\n",
        )
        .expect("write main template");
        fs::write(root.join("child.j2"), "hello {{ name }}").expect("write child template");

        let canonical_root = ConfiningRoot::new(&root)
            .expect("canonical root")
            .as_path()
            .to_path_buf();
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            template_path,
        );
        let mut vars = Map::new();
        vars.insert("name".to_string(), Value::String("Rand".to_string()));

        let composer = ScComposeTemplateComposer::new();
        let result = composer.render_within_root(
            &source,
            &vars,
            &TemplateRoot {
                canonical_path: canonical_root,
            },
        );
        fs::remove_dir_all(&root).expect("remove isolated template root");

        // sc-compose ADR-0026 D13 preserves the final template newline.
        assert_eq!(result.expect("in-root render").text, "hello Rand\n");
        assert_eq!(composer.root_render_calls(), 1);
    }

    #[test]
    fn file_backed_rendering_rejects_a_missing_captured_file() {
        let root = temporary_root("missing-captured-file");
        let source = TemplateSource::file_backed(b"body".to_vec(), root.join("missing.txt.j2"));
        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &Map::new(),
                &TemplateRoot {
                    canonical_path: fs::canonicalize(&root).expect("canonical root"),
                },
            )
            .expect_err("rendering must not fall back when the captured file disappears");
        fs::remove_dir_all(&root).expect("remove isolated template root");

        assert_eq!(error.code(), atm_error::TEMPLATE_LOAD_FAILED);
    }

    #[test]
    fn file_backed_operations_require_a_canonical_source_path() {
        let root = TemplateRoot {
            canonical_path: temporary_root("missing-source-path"),
        };
        let source = TemplateSource::stored(b"body".to_vec(), Some(TemplateOutputFormat::Text));
        let composer = ScComposeTemplateComposer::new();

        let render_error = composer
            .render_within_root(&source, &Map::new(), &root)
            .expect_err("stored source cannot load dependencies");
        let compose_error = composer
            .render_within_root(&source, &Map::new(), &root)
            .expect_err("stored source cannot compose from the filesystem");
        fs::remove_dir_all(&root.canonical_path).expect("remove isolated template root");

        assert_eq!(
            render_error.code(),
            atm_error::TEMPLATE_CLASSIFICATION_INVALID
        );
        assert_eq!(
            compose_error.code(),
            atm_error::TEMPLATE_CLASSIFICATION_INVALID
        );
    }

    #[test]
    fn stored_render_requires_an_admission_output_format() {
        let error = ScComposeTemplateComposer::new()
            .render_without_includes(&TemplateSource::stored(b"body".to_vec(), None), &Map::new())
            .expect_err("legacy rows cannot claim checked-render compatibility");

        assert_eq!(error.code(), atm_error::ATM_MAILBOX_READ_FAILED);
    }

    #[test]
    fn production_adapter_compose_matches_sc_compose_file_mode() {
        let root = temporary_root("compose-file");
        let template_path = root.join("notice.j2");
        let raw = "---\nrequired_variables:\n  - name\n---\nHello {{ name }}!\n";
        fs::write(&template_path, raw).expect("write template");
        let source = TemplateSource::file_backed(
            raw.as_bytes().to_vec(),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let mut vars = Map::new();
        vars.insert("name".to_owned(), Value::String("Rand".to_owned()));
        let composer = ScComposeTemplateComposer::new();
        let canonical_root = fs::canonicalize(&root).expect("canonical root");
        let rendered = composer
            .render_within_root(
                &source,
                &vars,
                &TemplateRoot {
                    canonical_path: canonical_root,
                },
            )
            .expect("compose through adapter");

        assert_eq!(rendered.text, "Hello Rand!\n");
    }

    #[test]
    fn trailing_variable_newlines_match_sc_compose_1_11() {
        let root = temporary_root("variable-trailing-newline");
        let path = root.join("template.j2");
        let vars = Map::from_iter([("x".to_owned(), Value::String("Rand\n\n".to_owned()))]);
        let composer = ScComposeTemplateComposer::new();
        for (raw, expected) in [
            (
                "---\nrequired_variables:\n  - x\n---\nHello {{ x }}\n",
                "Hello Rand\n",
            ),
            (
                "---\r\nrequired_variables:\r\n  - x\r\n---\r\nHello {{ x }}\r\n",
                "Hello Rand\r\n",
            ),
        ] {
            fs::write(&path, raw).expect("write template");
            let file = TemplateSource::file_backed(
                raw.as_bytes().to_vec(),
                fs::canonicalize(&path).unwrap(),
            );
            let stored =
                TemplateSource::stored(raw.as_bytes().to_vec(), Some(TemplateOutputFormat::Text));
            let template_root = TemplateRoot {
                canonical_path: fs::canonicalize(&root).unwrap(),
            };
            assert_eq!(
                composer
                    .render_within_root(&file, &vars, &template_root)
                    .unwrap()
                    .text,
                expected
            );
            assert_eq!(
                composer
                    .render_without_includes(&stored, &vars)
                    .unwrap()
                    .text,
                expected
            );
        }
        fs::remove_dir_all(&root).expect("remove isolated template root");
    }

    #[test]
    fn production_adapter_renders_json_booleans_with_sc_compose_parity() {
        let root = temporary_root("compose-boolean-parity");
        let template_path = root.join("boolean-parity.md.j2");
        let raw = "---\nrequired_variables:\n  - enabled\n  - disabled\n  - selection\n  - selection.checker_defect\n---\n{{ enabled }} {{ disabled }} {{ selection | tojson }} {{ selection.checker_defect }}";
        fs::write(&template_path, raw).expect("write template");
        let source = TemplateSource::file_backed(
            raw.as_bytes().to_vec(),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let vars = Map::from_iter([
            ("enabled".to_owned(), Value::Bool(false)),
            ("disabled".to_owned(), Value::Bool(true)),
            ("selection".to_owned(), json!({ "checker_defect": false })),
        ]);
        let template_root = TemplateRoot {
            canonical_path: fs::canonicalize(&root).expect("canonical root"),
        };
        let composer = ScComposeTemplateComposer::new();

        for rendered in [
            composer.render_within_root(&source, &vars, &template_root),
            composer.render_within_root(&source, &vars, &template_root),
        ] {
            assert_eq!(
                rendered.expect("compose JSON booleans").text,
                "false true {\"checker_defect\":false} false"
            );
        }
        fs::remove_dir_all(&root).expect("remove isolated template root");
    }

    #[test]
    fn boolean_lists_and_stored_render_match_sc_compose_cli_output() {
        let root = temporary_root("compose-boolean-list-parity");
        let template_path = root.join("boolean-list.md.j2");
        let raw = "---\nrequired_variables:\n  - flags\n---\n{{ flags | tojson }}\n{% for flag in flags %}{{ flag }}{% if not loop.last %} {% endif %}{% endfor %}";
        fs::write(&template_path, raw).expect("write template");
        let vars_path = root.join("vars.json");
        fs::write(&vars_path, r#"{"flags":[true,false,true]}"#).expect("write vars");
        let direct = Command::new("sc-compose")
            .args([
                "render",
                "--root",
                root.to_str().expect("root path is UTF-8"),
                "--file",
                template_path.to_str().expect("template path is UTF-8"),
                "--var-file",
                vars_path.to_str().expect("vars path is UTF-8"),
            ])
            .output()
            .expect("CI installs pinned sc-compose before running parity tests");
        assert!(
            direct.status.success(),
            "direct sc-compose render failed: {}",
            String::from_utf8_lossy(&direct.stderr)
        );
        let direct_text = String::from_utf8(direct.stdout).expect("sc-compose output is UTF-8");
        let direct_body = direct_text.strip_suffix('\n').unwrap_or(&direct_text);

        let source = TemplateSource::file_backed(
            raw.as_bytes().to_vec(),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let template_root = TemplateRoot {
            canonical_path: fs::canonicalize(&root).expect("canonical root"),
        };
        let composer = ScComposeTemplateComposer::new();
        let vars = Map::from_iter([("flags".to_owned(), json!([true, false, true]))]);
        let file_render = composer
            .render_within_root(&source, &vars, &template_root)
            .expect("file render");
        let stored_render = composer
            .render_without_includes(
                &TemplateSource::stored(raw.as_bytes().to_vec(), Some(TemplateOutputFormat::Text)),
                &vars,
            )
            .expect("stored render");

        assert_eq!(direct_body, "[true,false,true]\ntrue false true");
        assert_eq!(file_render.text, direct_body);
        assert_eq!(stored_render.text, direct_body);
        fs::remove_dir_all(&root).expect("remove isolated template root");
    }

    #[test]
    fn production_adapter_rejects_include_escaping_declared_root() {
        let parent = temporary_root("escape-parent");
        let root = parent.join("root");
        fs::create_dir_all(&root).expect("create root");
        let template_path = root.join("main.j2");
        fs::write(&template_path, "@<../outside.j2>\n").expect("write main template");
        fs::write(parent.join("outside.j2"), "must not load").expect("write escaped template");

        let canonical_root = ConfiningRoot::new(&root)
            .expect("canonical root")
            .as_path()
            .to_path_buf();
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            template_path,
        );
        let result = ScComposeTemplateComposer::new().render_within_root(
            &source,
            &Map::new(),
            &TemplateRoot {
                canonical_path: canonical_root,
            },
        );
        fs::remove_dir_all(&parent).expect("remove isolated template parent");

        let error = result.expect_err("escape must be rejected before render");
        assert_eq!(error.code(), atm_error::TEMPLATE_INCLUDE_UNRESOLVED);
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| cause.contains("escapes confinement root")),
            "upstream confinement diagnostic must be preserved: {error}"
        );
    }

    #[test]
    fn production_adapter_compose_maps_include_escape_to_typed_error() {
        let parent = temporary_root("compose-escape-parent");
        let root = parent.join("root");
        fs::create_dir_all(&root).expect("create root");
        let template_path = root.join("main.j2");
        fs::write(&template_path, "@<../outside.j2>\n").expect("write main template");
        fs::write(parent.join("outside.j2"), "must not load").expect("write escaped template");
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &Map::new(),
                &TemplateRoot {
                    canonical_path: fs::canonicalize(&root).expect("canonical root"),
                },
            )
            .expect_err("native composition must preserve root confinement");
        fs::remove_dir_all(&parent).expect("remove isolated template parent");

        assert_eq!(error.code(), atm_error::TEMPLATE_INCLUDE_UNRESOLVED);
    }

    #[test]
    fn production_adapter_compose_maps_missing_include_to_typed_error() {
        let root = temporary_root("compose-missing-include");
        let template_path = root.join("main.j2");
        fs::write(&template_path, "@<missing.j2>\n").expect("write main template");
        let source = TemplateSource::file_backed(
            fs::read(&template_path).expect("read template"),
            fs::canonicalize(&template_path).expect("canonical template"),
        );
        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &Map::new(),
                &TemplateRoot {
                    canonical_path: fs::canonicalize(&root).expect("canonical root"),
                },
            )
            .expect_err("missing include must not be converted into a generic render failure");
        fs::remove_dir_all(&root).expect("remove isolated template root");

        assert_eq!(error.code(), atm_error::TEMPLATE_INCLUDE_UNRESOLVED);
    }

    #[test]
    fn an15_boundary_probe_rejects_one_hundred_confined_include_escape_vectors() {
        let parent = temporary_root("an15-include-escape-parent");
        let root = parent.join("root");
        fs::create_dir_all(&root).expect("create root");
        let canonical_root = ConfiningRoot::new(&root)
            .expect("canonical root")
            .as_path()
            .to_path_buf();

        for case_index in 0..100 {
            let (include, shape) = match case_index % 5 {
                0 => (format!("../outside-{case_index}.j2"), "parent"),
                1 => (format!("./../outside-{case_index}.j2"), "current-parent"),
                2 => (
                    format!("nested/../../outside-{case_index}.j2"),
                    "nested-parent",
                ),
                3 => (format!(".././outside-{case_index}.j2"), "parent-current"),
                _ => (
                    format!("nested/.././../outside-{case_index}.j2"),
                    "nested-current-parent",
                ),
            };
            eprintln!("AN15_CASE_SHAPE={shape}");
            let template_path = root.join(format!("main-{case_index}.j2"));
            fs::write(&template_path, format!("@<{include}>\\n")).expect("write escaping template");
            fs::write(
                parent.join(format!("outside-{case_index}.j2")),
                "must not load",
            )
            .expect("write outside template");
            let source = TemplateSource::file_backed(
                fs::read(&template_path).expect("read template"),
                template_path,
            );
            let error = ScComposeTemplateComposer::new()
                .render_within_root(
                    &source,
                    &Map::new(),
                    &TemplateRoot {
                        canonical_path: canonical_root.clone(),
                    },
                )
                .expect_err("outside include must be rejected");
            assert_eq!(error.code(), atm_error::TEMPLATE_INCLUDE_UNRESOLVED);
        }
        fs::remove_dir_all(&parent).expect("remove isolated template parent");
    }

    #[test]
    fn production_adapter_rejects_a_file_changed_after_source_capture() {
        let root = temporary_root("changed-after-capture");
        let template_path = root.join("main.j2");
        fs::write(&template_path, "first").expect("write template");
        let canonical_root = fs::canonicalize(&root).expect("canonical root");
        let canonical_template = fs::canonicalize(&template_path).expect("canonical template");
        let source = TemplateSource::file_backed(
            fs::read(&canonical_template).expect("read captured template"),
            canonical_template.clone(),
        );
        fs::write(&canonical_template, "second").expect("modify template after capture");

        let result = ScComposeTemplateComposer::new().render_within_root(
            &source,
            &Map::new(),
            &TemplateRoot {
                canonical_path: canonical_root,
            },
        );
        fs::remove_dir_all(&root).expect("remove isolated template root");

        let error = result.expect_err("changed source must not produce a verification render");
        assert_eq!(error.code(), atm_error::TEMPLATE_RENDER_VERIFICATION_FAILED);
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| cause.contains("changed after it was loaded"))
        );
    }

    #[test]
    fn production_adapter_reports_missing_required_variable_once() {
        let root = temporary_root("missing-required-variable");
        let template_path = root.join("main.j2");
        fs::write(
            &template_path,
            "---\nrequired_variables:\n  - required\n---\n{{ required }}",
        )
        .expect("write template");
        let canonical_root = fs::canonicalize(&root).expect("canonical root");
        let canonical_template = fs::canonicalize(&template_path).expect("canonical template");
        let source = TemplateSource::file_backed(
            fs::read(&canonical_template).expect("read template"),
            canonical_template,
        );

        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &Map::new(),
                &TemplateRoot {
                    canonical_path: canonical_root,
                },
            )
            .expect_err("missing required variable must fail composition");
        fs::remove_dir_all(&root).expect("remove isolated template root");

        assert_eq!(error.code(), atm_error::TEMPLATE_REQUIRED_VARIABLE_MISSING);
        assert!(error.message().contains("required"));
        assert!(atm_error::ErrorWire::of(&error).cause.is_none());
    }

    #[test]
    fn production_adapter_compose_maps_config_parse_to_inspection_error() {
        let root = temporary_root("compose-invalid-frontmatter");
        let template_path = root.join("main.j2");
        let raw = b"---\nrequired_variables: [\n---\nbody";
        fs::write(&template_path, raw).expect("write invalid frontmatter template");
        let canonical_root = fs::canonicalize(&root).expect("canonical root");
        let canonical_template = fs::canonicalize(&template_path).expect("canonical template");
        let source = TemplateSource::file_backed(raw.to_vec(), canonical_template);

        let error = ScComposeTemplateComposer::new()
            .render_within_root(
                &source,
                &Map::new(),
                &TemplateRoot {
                    canonical_path: canonical_root,
                },
            )
            .expect_err("config parse failures must fail composition");
        fs::remove_dir_all(&root).expect("remove isolated template root");

        assert_eq!(error.code(), atm_error::TEMPLATE_INSPECTION_PARSE_FAILED);
        assert!(error.message().contains("inspection parser"));
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| cause.contains("failed to parse YAML frontmatter")),
            "the typed ATM error must retain the upstream config diagnostic"
        );
    }
}
