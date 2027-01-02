use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::Result;
use atm_core::address::AgentAddress;
use atm_core::load_atm_config;
use atm_core::protocol::{
    CLI_SCHEMA_VERSION, CompatibilityPreflight, CompatibilityVerdict, HttpApiVersion,
    ReleaseVersion, RequestEnvelope, ResponseEnvelope,
};
use atm_core::send::{
    MessageClassification, NudgeMode, SendMessageSource, SendRequest, TemplateSendSource, input,
};
use atm_core::send_to::classify_recipient_locality;
// `RecipientLocality` itself is only referenced (unqualified) by the
// `#[cfg(unix)]` fan-out integration test in `mod tests` below; production
// code here only calls `classify_recipient_locality`, never names the
// return type.
#[cfg(all(test, unix))]
use atm_core::send_to::RecipientLocality;
use atm_core::types::{AgentIdentity, HostName, TaskId, TeamName};
use atm_daemon_bootstrap::with_default_peer_address_stores;
use atm_storage::{PeerConfigStore, RosterStore, TaskCloseOutcome, TaskOp, TrustedPeer};
use clap::Args;

use crate::commands::caller_context::{
    CallerChatIdOverride, CallerContextOverrides, CallerIdentityOverride, CallerTeamOverride,
    resolve_cli_mutation_caller_context, resolve_cli_mutation_caller_context_with_overrides,
};
use crate::commands::send_to::{land_attachments, resolve_atm_temp_for_cli};
use crate::commands::sender_roster::unrostered_sender_warning;
use crate::composition::{
    AtmHomePath, CliComposition, InvocationDir, resolve_command_runtime_context,
};
use crate::observability::CliObservability;
use crate::output;

mod peer_resolution;
#[cfg(test)]
use peer_resolution::resolve_trusted_ipv4_with_lookup;
use peer_resolution::{resolve_trusted_host, resolve_trusted_ipv4};

#[derive(Debug, Args)]
#[command(
    after_help = "Path-only bodies are admitted for compatibility but recorded as content_format=path-ref and warned on stderr; use `atm send --template <path> --vars <file>` to send rendered content, and `atm compose --template <path>` to preview it."
)]
/// Send one ATM mailbox message.
pub struct SendCommand {
    /// Recipient address for the message.
    #[arg(required_unless_present = "from_json", conflicts_with = "from_json")]
    to: Option<String>,

    /// Message body to send.
    #[arg(index = 2)]
    message: Option<String>,

    /// Override the team resolved from caller context.
    #[arg(long)]
    team: Option<String>,

    /// Route this send through the explicitly named host.
    ///
    /// Supplying this flag allows a same-identity send to be an intentional
    /// physical delivery test (for example, `--host localhost` or a same-host
    /// IP).
    /// This is wire-equivalent to a host-qualified recipient address. When
    /// both forms are supplied, they must name the same host.
    #[arg(long, value_name = "HOST")]
    host: Option<String>,

    /// Restrict the send to this caller chat ID.
    #[arg(long = "chat-id", conflicts_with = "actor")]
    chat_id: Option<String>,

    /// Act as this member instead of the environment identity.
    #[arg(long = "as")]
    actor: Option<String>,

    /// Assert the authenticated caller as a full ordinary agent@team address.
    /// This does not select or grant sender identity.
    #[arg(long, value_name = "AGENT@TEAM", conflicts_with_all = ["actor", "chat_id"])]
    from: Option<String>,

    /// Read the message body from this file.
    #[arg(long, conflicts_with = "from_json")]
    file: Option<PathBuf>,

    /// Read the message body from standard input.
    #[arg(long, conflicts_with = "from_json")]
    stdin: bool,

    /// Render and send a locally loaded template through the daemon-owned
    /// template admission path.
    #[arg(long, value_name = "PATH", conflicts_with = "from_json")]
    template: Option<PathBuf>,

    /// JSON object providing template variables. `-` reads this object from
    /// stdin; it is distinct from `--stdin`, which is a plain message source.
    #[arg(long, value_name = "FILE|-")]
    vars: Option<String>,

    /// One template variable. May be repeated; values parse as JSON when
    /// possible and otherwise remain strings.
    #[arg(long = "var", value_name = "KEY=VALUE")]
    var: Vec<String>,

    /// Capture current environment variables with this prefix at CLI
    /// composition time.
    #[arg(
        long = "env-prefix",
        value_name = "PREFIX",
        conflicts_with = "from_json"
    )]
    env_prefix: Option<String>,

    /// Attach a local file for Send-To delivery (ADR-055). May be repeated.
    /// A same-host recipient's files are staged under
    /// `$ATM_TEMP/send-to/<id>/`; a remote recipient's files are routed
    /// through that host's configured transfer script (see
    /// `docs/cross-host-file-transfer.md`). The landed path rides in the
    /// message text; there is no envelope change. Mutually exclusive with
    /// `--template` (structured template content and free-form attachment
    /// notes are not composed in this phase).
    // `pub(super)`: also read directly by `send_fan_out.rs`'s fan-out
    // send/staging orchestration (a sibling module under `commands`; see
    // RULE-003 note on `resolve_caller_context`).
    #[arg(long = "attach", value_name = "PATH", conflicts_with = "template")]
    pub(super) attach: Vec<PathBuf>,

    /// Read one `PickerOutput` JSON document
    /// (`{"schema_version":1,"recipients":[...],"note":"..."}`) from stdin
    /// and send one immutable message per recipient (ADR-055). Mutually
    /// exclusive with the positional recipient/message text, `--stdin`,
    /// `--file`, `--template`, and `--env-prefix`.
    #[arg(long = "from-json")]
    from_json: bool,

    /// Classify the message under this category.
    #[arg(long, value_name = "CATEGORY")]
    category: Option<String>,

    /// Add a tag to the message; may be repeated.
    #[arg(long = "tag", value_name = "TAG")]
    tag: Vec<String>,

    /// Record this content format with the message.
    #[arg(long = "content-format", value_name = "FORMAT")]
    content_format: Option<String>,

    /// Store this summary with the message.
    #[arg(long)]
    summary: Option<String>,

    /// Require the recipient to acknowledge the message.
    #[arg(long = "requires-ack", conflicts_with = "task_id")]
    pub(super) requires_ack: bool,

    /// Link this message to the task with this ID.
    #[arg(long = "task-id")]
    pub(super) task_id: Option<TaskId>,

    /// Close `--task-id` as completed after delivering this message as the report.
    #[arg(long = "task-complete", requires = "task_id")]
    pub(super) task_complete: bool,

    /// Validate and display the send without delivering it.
    #[arg(long)]
    pub(super) dry_run: bool,

    /// Emit the result as JSON.
    #[arg(long)]
    pub(super) json: bool,
}

/// Narrow construction input shared by the closed `atm task` command set and
/// the `send`/`queue` aliases. Message parsing remains owned by this module so
/// every task entry point produces the same canonical `WriteRequest`.
pub(super) struct TaskSendOptions {
    pub to: String,
    pub message: Option<String>,
    pub team: Option<String>,
    pub actor: Option<String>,
    pub file: Option<PathBuf>,
    pub stdin: bool,
    pub template: Option<PathBuf>,
    pub vars: Option<String>,
    pub task_id: Option<TaskId>,
    pub json: bool,
}

impl SendCommand {
    pub(super) fn for_task(options: TaskSendOptions) -> Self {
        Self {
            to: Some(options.to),
            message: options.message,
            team: options.team,
            host: None,
            chat_id: None,
            actor: options.actor,
            from: None,
            file: options.file,
            stdin: options.stdin,
            template: options.template,
            vars: options.vars,
            var: Vec::new(),
            env_prefix: None,
            attach: Vec::new(),
            from_json: false,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: options.task_id,
            task_complete: false,
            dry_run: false,
            json: options.json,
        }
    }

    fn message_validation_error(
        message: impl Into<String>,
        recovery: impl Into<String>,
    ) -> anyhow::Error {
        atm_error::atm_message_validation_failed(Into::<String>::into(message))
            .with_hint(Into::<String>::into(recovery))
            .into()
    }

    fn template_load_error(message: impl Into<String>) -> anyhow::Error {
        atm_error::template_load_failed(Into::<String>::into(message)).into()
    }

    fn template_classification_error(message: impl Into<String>) -> anyhow::Error {
        atm_error::template_classification_invalid(Into::<String>::into(message)).into()
    }

    /// Execute the `atm send` command.
    pub async fn run(self, observability: &CliObservability) -> Result<()> {
        self.run_with_mode(observability, NudgeMode::Immediate)
            .await
    }

    /// Execute this shared command surface with an explicit nudge mode.
    pub(crate) async fn run_with_mode(
        self,
        observability: &CliObservability,
        nudge_mode: NudgeMode,
    ) -> Result<()> {
        let command_name = self.validate_send_shape(nudge_mode)?;
        let (home_dir, current_dir) = resolve_command_runtime_context(command_name)?;
        if self.from_json {
            return self
                .run_from_json(
                    observability,
                    nudge_mode,
                    command_name,
                    home_dir,
                    current_dir,
                )
                .await;
        }
        let json = self.json;
        let task_alias = self.task_id.is_some() || self.task_complete;
        let attachment_note = self.land_attach_files_if_any(&current_dir).await?;
        let request = self
            .build_request_with_mode(
                home_dir.clone(),
                current_dir.clone(),
                nudge_mode,
                attachment_note,
            )
            .map_err(|error| {
                if task_alias {
                    Self::render_task_alias_error(error)
                } else {
                    error
                }
            })?;
        if let SendMessageSource::Template(source) = &request.message_source {
            let composer = atm_daemon_bootstrap::template_composer();
            atm_core::send::preflight_template_send(
                composer.as_ref(),
                source,
                request.max_message_bytes,
            )?;
        }
        let peer_host = request
            .to
            .as_ref()
            .and_then(|recipient| recipient.host())
            .cloned();
        let composition = CliComposition::bootstrap(
            command_name,
            observability,
            InvocationDir::new(&current_dir),
            AtmHomePath::new(&home_dir),
        )?;
        let caller_identity = request.caller_identity.clone();
        let caller_team = request.caller_team.clone();
        if request.task_id.is_some() || request.task_op.is_some() {
            preflight_task_op_compatibility(&composition).await?;
        }
        let mut outcome = match composition.send_hookable(request).await? {
            crate::composition::HookableOutcome::Normal(outcome) => outcome,
            crate::composition::HookableOutcome::Actions(response) => {
                println!("{}", output::print_hook_actions(&response));
                return Ok(());
            }
        };

        if let Some(warning) = unrostered_sender_warning(&caller_identity, &caller_team) {
            outcome.warnings.push(warning);
        }

        match peer_host.as_ref() {
            Some(peer_host) => output::print_send_result_to_peer(&outcome, json, peer_host),
            None => output::print_send_result(&outcome, json),
        }
    }

    fn validate_send_shape(&self, nudge_mode: NudgeMode) -> Result<&'static str> {
        let caller = self.resolve_caller_context()?;
        if caller.caller_identity.as_str() == atm_core::caller_context::UNREGISTERED_SENDER {
            if nudge_mode != NudgeMode::Immediate {
                return Err(atm_error::atm_identity_unavailable().into());
            }
            if self.from_json || !self.attach.is_empty() {
                return Err(atm_error::atm_message_validation_failed(
                    "unregistered sends cannot use attachments or multiple recipients",
                )
                .into());
            }
        }
        Ok(match nudge_mode {
            NudgeMode::Immediate => "send",
            NudgeMode::Deferred => "queue",
        })
    }

    fn render_task_alias_error(error: anyhow::Error) -> anyhow::Error {
        anyhow::anyhow!(
            error
                .downcast_ref::<sc_error::Error>()
                .map_or_else(|| error.to_string(), atm_error::render)
        )
    }

    /// Lands this invocation's `--attach` files (if any) for the single
    /// positional recipient, returning the decision-(d) message-text note to
    /// append. Resolves the recipient's classification independently of
    /// [`Self::build_request_with_mode`] (a second, cheap roster/peer-store
    /// read) so attachment landing -- real I/O -- can complete before the
    /// canonical write request is assembled.
    ///
    /// # Errors
    ///
    /// Returns an error when the recipient cannot be resolved, is
    /// host-qualified with no `local_host` configured (ADR-055 decision (f)),
    /// or attachment staging/transfer fails.
    async fn land_attach_files_if_any(
        &self,
        current_dir: &std::path::Path,
    ) -> Result<Option<String>> {
        if self.attach.is_empty() {
            return Ok(None);
        }
        let caller_context = self.resolve_caller_context()?;
        let target = self.target_with_explicit_host(&caller_context.caller_team)?;
        let address: AgentAddress = target.parse()?;
        let local_host = load_atm_config(current_dir)?.and_then(|config| config.local_host);
        let locality = classify_recipient_locality(address.host(), local_host.as_ref())?;
        let atm_temp = resolve_atm_temp_for_cli()?;
        let landing =
            land_attachments(&atm_temp, ulid::Ulid::generate(), &locality, &self.attach).await?;
        Ok(Some(atm_core::send_to::format_attachment_note(
            &landing.landed_dir,
            &self.attach,
        )))
    }

    #[cfg(test)]
    fn build_request(self, home_dir: PathBuf, current_dir: PathBuf) -> Result<SendRequest> {
        self.build_request_with_mode(home_dir, current_dir, NudgeMode::Immediate, None)
    }

    pub(super) fn build_request_with_mode(
        self,
        home_dir: PathBuf,
        current_dir: PathBuf,
        nudge_mode: NudgeMode,
        attachment_note: Option<String>,
    ) -> Result<SendRequest> {
        let max_message_bytes = load_atm_config(&current_dir)?
            .map(|config| {
                config.max_message_bytes.as_usize().ok_or_else(|| {
                    anyhow::anyhow!("configured max_message_bytes does not fit this platform")
                })
            })
            .transpose()?
            .unwrap_or(input::default_message_max_bytes());
        let caller_context = self.resolve_caller_context()?;
        let unregistered_session_id = (caller_context.caller_identity.as_str()
            == atm_core::caller_context::UNREGISTERED_SENDER
            && atm_core::caller_context::read_cli_identity_from_env()?.is_none()
            && !atm_core::caller_context::has_registered_cli_caller())
        .then(atm_core::caller_context::harness_session_from_env)
        .flatten();
        let target = self.target_with_explicit_host(&caller_context.caller_team)?;
        let classification = self.build_classification()?;
        let message_source =
            self.build_message_source(max_message_bytes, &current_dir, attachment_note.as_deref())?;
        let mut request = SendRequest::new(
            home_dir,
            current_dir,
            caller_context.caller_identity,
            &target,
            caller_context.caller_team,
            message_source,
            self.summary,
            self.requires_ack,
            self.task_id,
            self.dry_run,
        )
        .map(|mut request| {
            request.unregistered_session_id = unregistered_session_id;
            if self.task_complete {
                request.task_op = Some(TaskOp::Close {
                    outcome: TaskCloseOutcome::Completed,
                    reason: None,
                });
            }
            request
                .with_caller_chat_id(caller_context.caller_chat_id)
                .with_activity_observation(caller_context.activity_observation)
                .with_max_message_bytes(max_message_bytes)
                .with_classification(classification)
                .with_nudge_mode(nudge_mode)
        })
        .map_err(anyhow::Error::from)?;
        atm_core::send::validate_task_request(&mut request)?;
        if request.task_id.is_some() {
            request.nudge_mode = NudgeMode::Immediate;
        }
        Ok(request)
    }

    pub(super) fn build_task_close_request(
        mut self,
        home_dir: PathBuf,
        current_dir: PathBuf,
        task_id: TaskId,
        outcome: TaskCloseOutcome,
        reason: Option<String>,
    ) -> Result<SendRequest> {
        self.task_id = Some(task_id);
        self.task_complete = true;
        let mut request =
            self.build_request_with_mode(home_dir, current_dir, NudgeMode::default(), None)?;
        request.task_op = Some(TaskOp::Close { outcome, reason });
        Ok(request)
    }

    pub(super) fn build_task_start_request(
        mut self,
        home_dir: PathBuf,
        current_dir: PathBuf,
        task_id: TaskId,
    ) -> Result<SendRequest> {
        self.task_id = Some(task_id);
        self.task_complete = true;
        let mut request =
            self.build_request_with_mode(home_dir, current_dir, NudgeMode::default(), None)?;
        request.task_op = Some(TaskOp::Start);
        Ok(request)
    }

    fn target_with_explicit_host(&self, caller_team: &TeamName) -> Result<String> {
        if !self.requires_peer_authority_lookup(caller_team) {
            return self.legacy_target_with_explicit_host(caller_team);
        }

        // The shorthand is resolved at CLI composition time. The daemon and
        // HTTP request receive the same canonical AgentAddress as if the user
        // had typed the full `agent@team.host` form themselves.
        with_default_peer_address_stores(|roster_store, peer_store| {
            self.target_with_authorities(caller_team, roster_store, peer_store)
        })
        .map_err(Into::into)
    }

    /// Returns the required positional recipient. Only called from the
    /// ordinary (non-`--from-json`) path, where clap's `required_unless_present`
    /// guarantees `to` is present.
    fn to_str(&self) -> &str {
        self.to
            .as_deref()
            .expect("`to` is required unless --from-json is set (clap-enforced)")
    }

    fn requires_peer_authority_lookup(&self, caller_team: &TeamName) -> bool {
        if self
            .host
            .as_deref()
            .is_some_and(|host| !is_legacy_direct_host(host))
        {
            return true;
        }

        let Some((_, destination)) = self.to_str().trim().split_once('@') else {
            return false;
        };
        if destination.eq(caller_team.as_str()) {
            return false;
        }
        destination
            .split_once('.')
            .is_none_or(|(_, host)| !host.eq_ignore_ascii_case("localhost"))
    }

    fn target_with_authorities(
        &self,
        caller_team: &TeamName,
        roster_store: &(dyn RosterStore + Send + Sync),
        peer_store: &(dyn PeerConfigStore + Send + Sync),
    ) -> std::result::Result<String, sc_error::Error> {
        let known_teams = roster_store.list_teams()?;
        let peers = peer_store.list_trusted_peers()?;
        self.target_with_peer_records(caller_team, &known_teams, &peers)
    }

    fn target_with_peer_records(
        &self,
        caller_team: &TeamName,
        known_teams: &[TeamName],
        peers: &[TrustedPeer],
    ) -> std::result::Result<String, sc_error::Error> {
        let parsed = CliRecipientInput::parse(self.to_str())?;
        let recipient = resolve_cli_recipient(&parsed, caller_team, known_teams, peers)?;

        let explicit_host = self
            .host
            .as_deref()
            .map(|host| resolve_host_input(host, peers))
            .transpose()?;

        merge_recipient_host(recipient, explicit_host, caller_team).map(|target| target.to_string())
    }

    fn legacy_target_with_explicit_host(&self, caller_team: &TeamName) -> Result<String> {
        let explicit_host = self.host.as_deref().map(parse_host_input).transpose()?;
        let recipient: AgentAddress = self.to_str().parse().map_err(anyhow::Error::from)?;

        merge_recipient_host(recipient, explicit_host, caller_team)
            .map(|target| target.to_string())
            .map_err(Into::into)
    }

    fn build_message_source(
        &self,
        max_message_bytes: usize,
        current_dir: &std::path::Path,
        attachment_note: Option<&str>,
    ) -> Result<SendMessageSource> {
        if self.template.is_some() && (self.stdin || self.file.is_some() || self.message.is_some())
        {
            return Err(Self::message_validation_error(
                "--template is mutually exclusive with message text, --file, and --stdin",
                "Use `--template <path>` by itself, then pass template data through --vars, --var, or --env-prefix.",
            ));
        }
        if self.stdin && self.file.is_some() {
            return Err(Self::message_validation_error(
                "--stdin and --file are mutually exclusive",
                "Choose exactly one message source: either pass `--stdin` or `--file <path>` before retrying `atm send`.",
            ));
        }

        if self.stdin && self.message.is_some() {
            return Err(Self::message_validation_error(
                "--stdin and positional message text are mutually exclusive",
                "Choose exactly one message source: either pass `--stdin` or provide positional message text before retrying `atm send`.",
            ));
        }

        if let Some(template) = &self.template {
            return self
                .build_template_source(template, current_dir)
                .map(SendMessageSource::Template);
        }

        if self.vars.is_some() || !self.var.is_empty() || self.env_prefix.is_some() {
            return Err(Self::message_validation_error(
                "template-only option supplied without --template",
                "Pass `--template <path>` before using --vars, --var, or --env-prefix.",
            ));
        }

        match (&self.file, self.stdin, &self.message) {
            (Some(path), false, message) => Ok(SendMessageSource::File {
                path: path.clone(),
                message: combine_message_with_attachment_note(message.clone(), attachment_note),
            }),
            // stdin is a CLI-owned input source. Materialize it before
            // bootstrapping the daemon so a wire request can never ask the
            // daemon (whose stdin is intentionally null) to read it.
            (None, true, None) => input::read_message_from_stdin_with_limit(max_message_bytes)
                .map(|message| {
                    SendMessageSource::Inline(
                        combine_message_with_attachment_note(Some(message), attachment_note)
                            .expect("stdin always supplies message text"),
                    )
                })
                .map_err(Into::into),
            (None, false, Some(message)) => Ok(SendMessageSource::Inline(
                combine_message_with_attachment_note(Some(message.clone()), attachment_note)
                    .expect("positional message text is present"),
            )),
            (None, false, None) => {
                if let Some(note) = attachment_note {
                    // `--attach` alone, with no other message source, is a
                    // valid Send-To invocation: the decision-(d) note is the
                    // entire message body.
                    Ok(SendMessageSource::Inline(note.to_string()))
                } else {
                    Err(Self::message_validation_error(
                        "provide message text, --file, --stdin, or --attach",
                        "Pass positional message text, `--file <path>`, `--stdin`, or `--attach <path>` before retrying `atm send`.",
                    ))
                }
            }
            (Some(_), true, _) => unreachable!("validated above"),
            (None, true, Some(_)) => unreachable!("validated above"),
        }
    }

    fn build_template_source(
        &self,
        template: &std::path::Path,
        current_dir: &std::path::Path,
    ) -> Result<TemplateSendSource> {
        let template_path = if template.is_absolute() {
            template.to_path_buf()
        } else {
            current_dir.join(template)
        };
        let canonical_template_path = std::fs::canonicalize(&template_path).map_err(|error| {
            Self::template_load_error(format!("template could not be resolved: {error}"))
        })?;
        let canonical_template_root = canonical_template_path
            .parent()
            .ok_or_else(|| Self::template_load_error("template path has no parent directory"))?
            .to_path_buf();
        let raw_file_bytes = std::fs::read(&canonical_template_path).map_err(|error| {
            Self::template_load_error(format!("template could not be read: {error}"))
        })?;
        let var_file_values = self.read_var_file(current_dir)?;
        let explicit_values = parse_assignment_values(&self.var)?;
        let environment_values = capture_environment_values(self.env_prefix.as_deref())?;
        Ok(TemplateSendSource {
            canonical_template_path,
            canonical_template_root,
            raw_file_bytes,
            input_defaults: serde_json::Map::new(),
            var_file_values,
            explicit_values,
            environment_values,
        })
    }

    fn build_classification(&self) -> Result<MessageClassification> {
        let category = normalize_optional_label(self.category.as_deref(), "category")?;
        let content_format =
            normalize_optional_label(self.content_format.as_deref(), "content format")?;
        let tags = parse_tags(&self.tag)?;
        validate_classification(&category, &tags, &content_format)?;
        Ok(MessageClassification {
            category,
            tags,
            content_format,
        })
    }

    fn read_var_file(
        &self,
        current_dir: &std::path::Path,
    ) -> Result<serde_json::Map<String, serde_json::Value>> {
        let Some(source) = self.vars.as_deref() else {
            return Ok(serde_json::Map::new());
        };
        let contents = if source == "-" {
            use std::io::Read as _;
            let mut input = String::new();
            std::io::stdin()
                .read_to_string(&mut input)
                .map_err(|error| {
                    Self::template_load_error(format!("--vars stdin could not be read: {error}"))
                })?;
            input
        } else {
            let path = std::path::Path::new(source);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                current_dir.join(path)
            };
            std::fs::read_to_string(path).map_err(|error| {
                Self::template_load_error(format!("--vars file could not be read: {error}"))
            })?
        };
        let value: serde_json::Value = serde_json::from_str(&contents).map_err(|error| {
            Self::template_load_error(format!("--vars must contain a JSON object: {error}"))
        })?;
        value
            .as_object()
            .cloned()
            .ok_or_else(|| Self::template_load_error("--vars must contain a JSON object"))
    }

    /// Resolves the caller's identity/team/chat-id, shared by both the
    /// ordinary single-recipient path and `--from-json`'s fan-out
    /// (`send_fan_out.rs`, a sibling module: RULE-003 keeps this file under
    /// the 1000-non-test-line cap).
    pub(super) fn resolve_caller_context(&self) -> Result<atm_core::caller_context::CallerContext> {
        let resolved = if self.actor.is_some() || self.chat_id.is_some() {
            resolve_cli_mutation_caller_context_with_overrides(CallerContextOverrides {
                identity_override: self.actor.as_deref().map(CallerIdentityOverride),
                chat_id_override: self.chat_id.as_deref().map(CallerChatIdOverride),
                team_override: self.team.as_deref().map(CallerTeamOverride),
            })
        } else {
            resolve_cli_mutation_caller_context(self.team.as_deref().map(CallerTeamOverride))
        };
        let caller_context = match resolved {
            Ok(caller) => caller,
            Err(error)
                if error.is(atm_error::ATM_IDENTITY_UNAVAILABLE)
                    && atm_core::caller_context::read_cli_identity_from_env()?.is_none()
                    && self.actor.is_none()
                    && self.chat_id.is_none() =>
            {
                atm_core::caller_context::harness_session_from_env()
                    .ok_or_else(atm_error::atm_identity_unavailable)?;
                let explicit_team = self.team.as_deref().map(str::parse).transpose()?;
                let target_team = self
                    .to
                    .as_deref()
                    .and_then(|target| target.parse::<AgentAddress>().ok())
                    .and_then(|address| address.team().cloned());
                let team = match atm_core::caller_context::read_cli_team_from_env()?
                    .or(explicit_team)
                    .or(target_team)
                {
                    Some(team) => team,
                    None => load_atm_config(&std::env::current_dir()?)?
                        .and_then(|config| config.default_team)
                        .ok_or_else(atm_error::atm_identity_unavailable)?,
                };
                let member = atm_core::caller_context::UNREGISTERED_SENDER.parse()?;
                atm_core::caller_context::CallerContext {
                    caller_identity: member,
                    caller_chat_id: None,
                    caller_team: team.clone(),
                    activity_observation: None,
                }
            }
            Err(error) => return Err(error.into()),
        };
        self.validate_from_assertion(&caller_context)?;
        Ok(caller_context)
    }

    fn validate_from_assertion(
        &self,
        caller_context: &atm_core::caller_context::CallerContext,
    ) -> Result<()> {
        let Some(value) = self.from.as_deref() else {
            return Ok(());
        };
        let address = value.parse::<AgentAddress>().map_err(|_| {
            Self::message_validation_error(
                "--from requires a full ordinary <agent>@<team> address",
                "Use the same full agent@team address as ATM_IDENTITY and the resolved caller team.",
            )
        })?;
        let Some(team) = address.team() else {
            return Err(Self::message_validation_error(
                "--from requires a full ordinary <agent>@<team> address",
                "Use the same full agent@team address as ATM_IDENTITY and the resolved caller team.",
            ));
        };
        if address.chat_id().is_some() || address.host().is_some() || address.to_string() != value {
            return Err(Self::message_validation_error(
                "--from accepts only a canonical <agent>@<team> address without chat or host qualification",
                "Use a canonical full agent@team address.",
            ));
        }
        if address.agent() != &caller_context.caller_identity || team != &caller_context.caller_team
        {
            return Err(Self::message_validation_error(
                format!(
                    "--from ({address}) must match the authenticated caller {}@{}",
                    caller_context.caller_identity, caller_context.caller_team
                ),
                "Use the caller identity from ATM_IDENTITY and the resolved caller team from --team or ATM_TEAM.",
            ));
        }
        Ok(())
    }
}

pub(super) async fn preflight_task_op_compatibility(
    composition: &CliComposition<'_>,
) -> Result<(), sc_error::Error> {
    preflight_daemon_api(
        composition,
        HttpApiVersion::parse("1.5.0")?,
        "task operation",
    )
    .await
}

pub(super) async fn preflight_daemon_api(
    composition: &CliComposition<'_>,
    minimum: HttpApiVersion,
    verb: &str,
) -> Result<(), sc_error::Error> {
    let response = composition
        .execute_request(RequestEnvelope::CompatibilityPreflight(
            CompatibilityPreflight {
                client_release: ReleaseVersion::current(),
                cli_schema_version: CLI_SCHEMA_VERSION,
                http_api_version: HttpApiVersion::current(),
            },
        ))
        .await?;
    match response {
        ResponseEnvelope::CompatibilityVerdict(verdict) => {
            require_daemon_api(&verdict, minimum, verb)
        }
        other => Err(atm_error::atm_daemon_unavailable_default(format!(
            "daemon returned an unexpected response for {verb} compatibility preflight: {other:?}"
        ))),
    }
}

#[cfg(test)]
fn require_task_op_compatibility(response: ResponseEnvelope) -> Result<(), sc_error::Error> {
    match response {
        ResponseEnvelope::CompatibilityVerdict(verdict) => {
            require_daemon_api(&verdict, HttpApiVersion::parse("1.5.0")?, "task operation")
        }
        other => Err(atm_error::atm_daemon_unavailable_default(format!(
            "daemon returned an unexpected response for task-operation compatibility preflight: {other:?}"
        ))),
    }
}

pub(super) fn require_daemon_api(
    verdict: &CompatibilityVerdict,
    minimum: HttpApiVersion,
    verb: &str,
) -> Result<(), sc_error::Error> {
    match verdict {
        CompatibilityVerdict::Compatible {
            daemon_http_api_version,
            ..
        } if daemon_http_api_version >= &minimum => Ok(()),
        CompatibilityVerdict::Compatible {
            daemon_http_api_version,
            ..
        } => Err(atm_error::atm_client_daemon_version_incompatible(format!(
            "{verb} requires client HTTP API {} and daemon HTTP API >= {minimum}; daemon reports {daemon_http_api_version}",
            HttpApiVersion::current(),
        ))),
        CompatibilityVerdict::Incompatible {
            client_http_api_version,
            daemon_http_api_version,
            code,
            ..
        } => Err(atm_error::from_code_with_defaults(
            *code,
            format!(
                "{verb} compatibility mismatch: client HTTP API {client_http_api_version}, daemon HTTP API {daemon_http_api_version}; daemon must support >= {minimum}"
            ),
        )),
    }
}

/// Combines optional message text with the decision-(d) attachment note:
/// both present join with a blank line; either alone passes through
/// unchanged; neither present is `None`. `pub(super)`: also consumed by
/// `send_fan_out.rs`'s per-recipient fan-out send.
pub(super) fn combine_message_with_attachment_note(
    message: Option<String>,
    note: Option<&str>,
) -> Option<String> {
    match (message, note) {
        (Some(message), Some(note)) => Some(format!("{message}\n\n{note}")),
        (Some(message), None) => Some(message),
        (None, Some(note)) => Some(note.to_string()),
        (None, None) => None,
    }
}

fn resolve_cli_recipient(
    input: &CliRecipientInput,
    caller_team: &TeamName,
    known_teams: &[TeamName],
    peers: &[TrustedPeer],
) -> std::result::Result<AgentAddress, sc_error::Error> {
    let Some(destination) = input.destination.as_deref() else {
        return cli_recipient_address(input, None, None);
    };
    if destination == caller_team.as_str() {
        return cli_recipient_address(input, Some(caller_team.clone()), None);
    }
    if let Some(team) = known_teams.iter().find(|team| team.as_str() == destination) {
        return cli_recipient_address(input, Some(team.clone()), None);
    }
    resolve_cli_destination(input, destination, caller_team, peers)
}

fn resolve_cli_destination(
    input: &CliRecipientInput,
    destination: &str,
    caller_team: &TeamName,
    peers: &[TrustedPeer],
) -> std::result::Result<AgentAddress, sc_error::Error> {
    if Ipv4Addr::from_str(destination).is_ok() {
        let host = resolve_host_input(destination, peers)?;
        return cli_recipient_address(input, Some(caller_team.clone()), Some(host));
    }
    let has_team_host_shape = destination.contains('.');
    if let Some((team, host_input)) = destination.split_once('.') {
        let team = team.parse::<TeamName>()?;
        if let Some(host) = try_resolve_host_input(host_input, peers)? {
            return cli_recipient_address(input, Some(team), Some(host));
        }
    }
    if let Some(host) = resolve_trusted_host(destination, peers)? {
        return cli_recipient_address(input, Some(caller_team.clone()), Some(host));
    }
    if has_team_host_shape {
        return Err(peer_resolution_error(
            format!("no enabled trusted peer matches '{destination}'"),
            "Run `atm peer trust list`; add or enable the intended peer, then retry using `agent@team.host`.",
        ));
    }
    Err(peer_resolution_error(
        format!("'{destination}' is neither a known local team nor an enabled trusted peer"),
        "Use `atm team list` to select a local team, or add/list the peer with `atm peer trust list` and retry with `agent@team.host`.",
    ))
}

fn cli_recipient_address(
    input: &CliRecipientInput,
    team: Option<TeamName>,
    host: Option<HostName>,
) -> std::result::Result<AgentAddress, sc_error::Error> {
    AgentAddress::new(
        input.identity.agent.clone(),
        input.identity.chat_id.clone(),
        team,
        host,
    )
}

/// CLI-only recipient syntax before a destination is normalized against the
/// local roster and durable peer authorities. It intentionally never crosses
/// into `atm-core`: every downstream boundary receives `AgentAddress`.
#[derive(Debug)]
struct CliRecipientInput {
    identity: AgentIdentity,
    destination: Option<String>,
}

impl CliRecipientInput {
    fn parse(raw: &str) -> std::result::Result<Self, sc_error::Error> {
        let raw = raw.trim();
        let Some((identity, destination)) = raw.split_once('@') else {
            return Ok(Self {
                identity: raw.parse()?,
                destination: None,
            });
        };
        if destination.contains('@') {
            return Err(atm_error::atm_address_parse_failed(
                "address may contain only one '@'",
            ));
        }
        if destination.is_empty() {
            return Err(atm_error::atm_address_parse_failed(
                "destination must not be empty",
            ));
        }
        Ok(Self {
            identity: identity.parse()?,
            destination: Some(destination.to_string()),
        })
    }
}

/// Merges an optional CLI `--host` with an already parsed recipient.
///
/// This is deliberately CLI-only: callers have either canonicalized the host
/// against trusted peer records or validated a diagnostic direct host. The
/// returned address is therefore the ordinary canonical `AgentAddress` that
/// crosses the daemon and HTTP boundaries.
fn merge_recipient_host(
    recipient: AgentAddress,
    explicit_host: Option<HostName>,
    caller_team: &TeamName,
) -> std::result::Result<AgentAddress, sc_error::Error> {
    if let (Some(address_host), Some(flag_host)) = (recipient.host(), explicit_host.as_ref())
        && !address_host
            .as_str()
            .eq_ignore_ascii_case(flag_host.as_str())
    {
        return Err(peer_resolution_error(
            "recipient host and --host disagree",
            "Use the same host in both places, or specify it once with either `recipient@team.host` or `--host <host>`.",
        ));
    }

    if recipient.host().is_some() || explicit_host.is_none() {
        return Ok(recipient);
    }

    AgentAddress::new(
        recipient.agent().clone(),
        recipient.chat_id().cloned(),
        Some(
            recipient
                .team()
                .cloned()
                .unwrap_or_else(|| caller_team.clone()),
        ),
        explicit_host,
    )
}

fn parse_host_input(raw_host: &str) -> Result<HostName> {
    raw_host.parse::<HostName>().map_err(|_source| {
        SendCommand::message_validation_error(
            "invalid --host",
            "Pass a valid hostname or IP address to `--host` before retrying `atm send`.",
        )
    })
}

fn is_legacy_direct_host(raw_host: &str) -> bool {
    raw_host.eq_ignore_ascii_case("localhost")
}

fn resolve_host_input(
    raw_host: &str,
    peers: &[TrustedPeer],
) -> std::result::Result<HostName, sc_error::Error> {
    try_resolve_host_input(raw_host, peers)?.ok_or_else(|| {
        peer_resolution_error(
            format!("no enabled trusted peer matches '{raw_host}'"),
            "Run `atm peer trust list`; add or enable the intended peer, then retry using its registered hostname.",
        )
    })
}

fn try_resolve_host_input(
    raw_host: &str,
    peers: &[TrustedPeer],
) -> std::result::Result<Option<HostName>, sc_error::Error> {
    let host = raw_host.parse::<HostName>().map_err(|_source| {
        peer_resolution_error(
            "invalid host",
            "Pass a valid trusted hostname (optionally omitting terminal `.local`) or a diagnostic localhost/IP value.",
        )
    })?;
    if is_legacy_direct_host(host.as_str()) {
        return Ok(Some(host));
    }
    if let Ok(ip) = Ipv4Addr::from_str(host.as_str()) {
        return resolve_trusted_ipv4(ip, peers).map(Some);
    }
    resolve_trusted_host(host.as_str(), peers)
}

fn peer_resolution_error(
    message: impl Into<String>,
    recovery: impl Into<String>,
) -> sc_error::Error {
    atm_error::atm_message_validation_failed(Into::<String>::into(message))
        .with_hint(Into::<String>::into(recovery))
}

pub(crate) fn parse_assignment_values(
    values: &[String],
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let mut parsed = serde_json::Map::new();
    for raw in values {
        let (key, value) = raw.split_once('=').ok_or_else(|| {
            SendCommand::message_validation_error(
                format!("invalid --var '{raw}'"),
                "Use `--var key=value`; the key must not be blank.",
            )
        })?;
        if key.trim().is_empty() {
            return Err(SendCommand::message_validation_error(
                "template variable key must not be blank",
                "Use `--var key=value` with a non-blank key.",
            ));
        }
        let json_value = serde_json::from_str(value)
            .unwrap_or_else(|_| serde_json::Value::String(value.to_string()));
        parsed.insert(key.to_string(), json_value);
    }
    Ok(parsed)
}

pub(crate) fn capture_environment_values(
    prefix: Option<&str>,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let Some(prefix) = prefix else {
        return Ok(serde_json::Map::new());
    };
    if prefix.is_empty() {
        return Err(SendCommand::message_validation_error(
            "--env-prefix must not be empty",
            "Pass a non-empty prefix such as `ATM_TEMPLATE_`.",
        ));
    }
    Ok(std::env::vars()
        .filter_map(|(key, value)| {
            key.strip_prefix(prefix)
                .map(|name| (name.to_string(), serde_json::Value::String(value)))
        })
        .collect())
}

fn normalize_optional_label(value: Option<&str>, kind: &str) -> Result<Option<String>> {
    value
        .map(|value| {
            let value = value.trim();
            if value.is_empty() {
                Err(SendCommand::message_validation_error(
                    format!("template {kind} must not be blank"),
                    format!("Pass a non-blank --{} value.", kind.replace(' ', "-")),
                ))
            } else {
                Ok(value.to_string())
            }
        })
        .transpose()
}

fn parse_tags(raw_tags: &[String]) -> Result<Vec<String>> {
    let tags: Vec<String> = raw_tags
        .iter()
        .flat_map(|raw| raw.split(','))
        .map(str::trim)
        .map(str::to_string)
        .collect();
    if tags.iter().any(|tag| tag.is_empty()) {
        return Err(SendCommand::message_validation_error(
            "template tag must not be blank",
            "Use comma-separated non-blank tags, or repeat --tag.",
        ));
    }
    Ok(tags)
}

fn validate_classification(
    category: &Option<String>,
    tags: &[String],
    content_format: &Option<String>,
) -> Result<()> {
    const MAX_TAGS: usize = 16;
    if tags.len() > MAX_TAGS {
        return Err(SendCommand::template_classification_error(format!(
            "template tag count exceeds {MAX_TAGS}"
        )));
    }
    let valid_label = |label: &str| {
        !label.is_empty()
            && label.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'_' | b'.')
            })
    };
    if category.as_deref().is_some_and(|value| !valid_label(value))
        || content_format
            .as_deref()
            .is_some_and(|value| !valid_label(value))
        || tags.iter().any(|tag| !valid_label(tag))
    {
        return Err(SendCommand::template_classification_error(
            "template category, tag, and content format must use lowercase letters, digits, '-', '_', or '.'",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::num::NonZeroU16;
    use std::path::{Path, PathBuf};

    use super::{
        SendCommand, TaskSendOptions, require_task_op_compatibility,
        resolve_trusted_ipv4_with_lookup,
    };
    use crate::commands::send_fan_out::fan_out_result_json;
    // `FanOutRecipient`/`RecipientLocality`/`CliObservability` are consumed
    // only by the real transfer-script fan-out integration test below,
    // which is itself `#[cfg(unix)]` (it exercises a `#!/bin/sh` stub
    // script with no Windows equivalent) -- gating the imports the same
    // way avoids `unused_imports` on non-unix targets.
    #[cfg(unix)]
    use super::RecipientLocality;
    #[cfg(unix)]
    use crate::commands::send_fan_out::FanOutRecipient;
    #[cfg(unix)]
    use crate::observability::CliObservability;
    use atm_core::protocol::{
        CompatibilityVerdict, HttpApiVersion, ReleaseVersion, ResponseEnvelope,
    };
    use atm_core::roles::ROLE_TEAM_LEAD;
    use atm_core::send::{NudgeMode, SendMessageSource, input};
    use atm_core::test_support::{EnvGuard, TEST_SENDER};
    use atm_core::types::{TaskId, TeamName};
    use atm_storage::{HostName, TaskCloseOutcome, TaskOp, TrustedPeer};
    use clap::Parser;
    use serial_test::serial;
    use tempfile::TempDir;

    const TEST_TEAM: &str = "test-team";

    #[test]
    #[serial(env)]
    fn unregistered_send_uses_session_and_team_without_fabricating_identity() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", None),
            ("ATM_TEAM", None),
            ("CLAUDE_CODE_SESSION_ID", Some("fixture-session")),
            ("CODEX_THREAD_ID", None),
        ]);
        let mut command = send_command("team-lead@other-team", None);
        command.team = None;
        let caller = command.resolve_caller_context().unwrap();
        assert_eq!(caller.caller_identity.as_str(), "unregistered");
        assert_eq!(caller.caller_team.as_str(), "other-team");
        assert!(caller.activity_observation.is_none());
        let request = command.build_request(".".into(), ".".into()).unwrap();
        assert_eq!(
            request.unregistered_session_id.unwrap().as_ref(),
            "fixture-session"
        );
    }

    #[test]
    #[serial(env)]
    fn unregistered_send_requires_a_harness_session() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", None),
            ("ATM_TEAM", None),
            ("CLAUDE_CODE_SESSION_ID", None),
            ("CODEX_THREAD_ID", None),
        ]);
        let error = send_command("team-lead@test-team", None)
            .resolve_caller_context()
            .unwrap_err();
        assert!(
            error
                .downcast_ref::<sc_error::Error>()
                .unwrap()
                .is(atm_error::ATM_IDENTITY_UNAVAILABLE)
        );
    }

    #[test]
    #[serial(env)]
    fn unregistered_send_uses_ambient_team_before_other_team_sources() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", None),
            ("ATM_TEAM", Some("ambient-team")),
            ("CLAUDE_CODE_SESSION_ID", Some("fixture-session")),
            ("CODEX_THREAD_ID", None),
        ]);
        let caller = send_command("team-lead@other-team", None)
            .resolve_caller_context()
            .unwrap();
        assert_eq!(caller.caller_identity.as_str(), "unregistered");
        assert_eq!(caller.caller_team.as_str(), "ambient-team");
    }

    fn send_command(to: &str, host: Option<&str>) -> SendCommand {
        SendCommand {
            to: Some(to.to_string()),
            message: Some("hello".to_string()),
            team: Some(TEST_TEAM.to_string()),
            host: host.map(str::to_string),
            chat_id: None,
            actor: None,
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        }
    }

    fn trusted_peer(host: &str) -> TrustedPeer {
        TrustedPeer {
            host: host.parse::<HostName>().expect("host"),
            fingerprint: "a".repeat(64).parse().expect("fingerprint"),
            enabled: true,
            https_port: NonZeroU16::new(43101).expect("port"),
        }
    }

    fn known_teams() -> Vec<TeamName> {
        vec![
            TEST_TEAM.parse().expect("caller team"),
            "other-team".parse().expect("team"),
        ]
    }

    #[test]
    fn same_team_host_shorthand_builds_the_existing_canonical_target() {
        let command = send_command("arch-ctm@rand-m5", None);
        let target = command
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &known_teams(),
                &[trusted_peer("rand-m5.local")],
            )
            .expect("same-team host shorthand");

        assert_eq!(target, "arch-ctm@test-team.rand-m5.local");
    }

    #[test]
    fn m_dns_suffix_and_hostname_case_are_cli_only_conveniences() {
        let command = send_command("arch-ctm@RAND-M5.LOCAL", None);
        let target = command
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &known_teams(),
                &[trusted_peer("rand-m5.local")],
            )
            .expect("case-insensitive mDNS authority");

        assert_eq!(target, "arch-ctm@test-team.rand-m5.local");
    }

    #[test]
    fn dotted_m_dns_host_shorthand_is_not_mistaken_for_team_host_syntax() {
        let command = send_command("arch-ctm@fastpc4.radiant.local", None);
        let target = command
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &known_teams(),
                &[trusted_peer("fastpc4.radiant.local")],
            )
            .expect("multi-label mDNS authority");

        assert_eq!(target, "arch-ctm@test-team.fastpc4.radiant.local");
    }

    #[test]
    fn explicit_remote_team_preserves_team_and_canonicalizes_host() {
        let command = send_command("arch-ctm@other-team.rand-m5", None);
        let target = command
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &known_teams(),
                &[trusted_peer("rand-m5.local")],
            )
            .expect("explicit remote team host");

        assert_eq!(target, "arch-ctm@other-team.rand-m5.local");
    }

    #[test]
    fn explicit_team_host_form_wins_over_a_coincidentally_matching_full_hostname() {
        let command = send_command("arch-ctm@other-team.rand-m5.local", None);
        let target = command
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &known_teams(),
                &[
                    trusted_peer("rand-m5.local"),
                    trusted_peer("other-team.rand-m5.local"),
                ],
            )
            .expect("explicit team host form");

        assert_eq!(target, "arch-ctm@other-team.rand-m5.local");
    }

    #[test]
    fn known_team_wins_over_a_matching_host_shorthand() {
        let command = send_command("arch-ctm@other-team", None);
        let target = command
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &known_teams(),
                &[trusted_peer("other-team.local")],
            )
            .expect("known team retains legacy meaning");

        assert_eq!(target, "arch-ctm@other-team");
    }

    #[test]
    fn untrusted_and_ambiguous_host_shorthand_fail_with_recovery() {
        let caller_team = TEST_TEAM.parse().expect("caller team");
        let no_peer_error = send_command("arch-ctm@rand-m5", None)
            .target_with_peer_records(&caller_team, &known_teams(), &[])
            .expect_err("untrusted peer must fail closed");
        assert!(
            no_peer_error
                .to_string()
                .contains("neither a known local team nor an enabled trusted peer")
        );

        let ambiguous_error = send_command("arch-ctm@rand-m5", None)
            .target_with_peer_records(
                &caller_team,
                &known_teams(),
                &[trusted_peer("rand-m5.local"), trusted_peer("RAND-M5.LOCAL")],
            )
            .expect_err("ambiguous shorthand must fail closed");
        assert!(ambiguous_error.to_string().contains("ambiguous"));

        let no_fuzzy_error = send_command("arch-ctm@rand-m5.example", None)
            .target_with_peer_records(
                &caller_team,
                &known_teams(),
                &[trusted_peer("rand-m5.local")],
            )
            .expect_err("only terminal .local completion is permitted");
        assert!(
            no_fuzzy_error
                .to_string()
                .contains("no enabled trusted peer")
        );
    }

    #[test]
    fn explicit_host_flag_uses_the_same_trusted_authority_canonicalization() {
        let command = send_command("arch-ctm@test-team", Some("RAND-M5"));
        let target = command
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &known_teams(),
                &[trusted_peer("rand-m5.local")],
            )
            .expect("canonicalized --host");

        assert_eq!(target, "arch-ctm@test-team.rand-m5.local");
    }

    #[test]
    fn caller_team_remains_known_when_the_roster_is_empty() {
        let command = send_command("arch-ctm@test-team", Some("rand-m5"));
        let target = command
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &[],
                &[trusted_peer("rand-m5.local")],
            )
            .expect("caller team must not depend on a roster row");

        assert_eq!(target, "arch-ctm@test-team.rand-m5.local");
    }

    #[test]
    fn literal_ip_resolves_to_the_single_canonical_trusted_hostname() {
        let peers = [trusted_peer("rand-m5.local")];
        let canonical =
            resolve_trusted_ipv4_with_lookup(Ipv4Addr::new(192, 168, 1, 63), &peers, |_| {
                Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 63))])
            })
            .expect("single trusted authority");

        assert_eq!(canonical.as_str(), "rand-m5.local");
    }

    #[test]
    fn literal_ip_fails_closed_when_multiple_trusted_hosts_resolve_to_it() {
        let peers = [
            trusted_peer("rand-m5.local"),
            trusted_peer("fastpc4.radiant.local"),
        ];
        let error =
            resolve_trusted_ipv4_with_lookup(Ipv4Addr::new(192, 168, 1, 63), &peers, |_| {
                Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 63))])
            })
            .expect_err("shared IP must not choose a peer");

        assert!(error.to_string().contains("multiple enabled trusted peers"));
    }

    #[test]
    fn literal_ip_resolution_rejects_an_unbounded_enabled_peer_set() {
        let peers: Vec<TrustedPeer> = (0..33)
            .map(|index| trusted_peer(&format!("peer-{index}.local")))
            .collect();
        let error =
            resolve_trusted_ipv4_with_lookup(Ipv4Addr::new(192, 168, 1, 63), &peers, |_| {
                panic!("lookup must not begin after the preflight bound fails")
            })
            .expect_err("lookup set must remain bounded");

        assert!(error.to_string().contains("32-peer lookup bound"));
    }

    #[test]
    #[serial(env)]
    fn explicit_host_is_wire_equivalent_to_a_host_qualified_destination() {
        let _env = EnvGuard::set_many([("ATM_IDENTITY", Some(TEST_SENDER))]);
        let via_flag = send_command(&format!("{TEST_SENDER}@{TEST_TEAM}"), Some("localhost"))
            .build_request(".".into(), ".".into())
            .expect("explicit loopback host target");
        let via_destination = send_command(&format!("{TEST_SENDER}@{TEST_TEAM}.localhost"), None)
            .build_request(".".into(), ".".into())
            .expect("host-qualified destination");

        assert_eq!(
            via_flag.to.expect("flag target").to_string(),
            via_destination.to.expect("destination target").to_string(),
            "both forms must create the same host-qualified destination before shared self-send validation"
        );
    }

    #[test]
    fn legacy_explicit_host_compares_hostnames_case_insensitively() {
        let caller_team = TEST_TEAM.parse().expect("caller team");
        let target = send_command(
            &format!("{TEST_SENDER}@{TEST_TEAM}.LOCALHOST"),
            Some("localhost"),
        )
        .target_with_explicit_host(&caller_team)
        .expect("case-only loopback host difference must be accepted");

        assert_eq!(target, format!("{TEST_SENDER}@{TEST_TEAM}.LOCALHOST"));
    }

    #[test]
    #[serial(env)]
    fn explicit_localhost_qualifies_a_self_send_for_the_shared_guard() {
        let _env = EnvGuard::set_many([("ATM_IDENTITY", Some(TEST_SENDER))]);
        let request = send_command(&format!("{TEST_SENDER}@{TEST_TEAM}"), Some("localhost"))
            .build_request(".".into(), ".".into())
            .expect("same-host target");

        assert_eq!(
            request.to.expect("target").to_string(),
            format!("{TEST_SENDER}@{TEST_TEAM}.localhost")
        );
    }

    #[test]
    fn explicit_host_rejects_a_conflicting_destination_suffix() {
        let error = send_command("arch-ctm@test-team.rand-m5", Some("fastpc4"))
            .target_with_peer_records(
                &TEST_TEAM.parse().expect("caller team"),
                &known_teams(),
                &[trusted_peer("rand-m5.local"), trusted_peer("fastpc4.local")],
            )
            .expect_err("mismatched host selection must be rejected");

        assert!(
            error
                .to_string()
                .contains("recipient host and --host disagree")
        );
    }

    #[test]
    fn cli_accepts_the_explicit_host_flag() {
        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "hello",
            "--host",
            "localhost",
        ])
        .expect("documented explicit host command must parse");
    }

    #[test]
    fn requires_ack_conflicts_with_task_id() {
        let error = crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "assignment",
            "--requires-ack",
            "--task-id",
            "T1",
        ])
        .expect_err("task assignments cannot request acknowledgement");
        assert!(
            error.to_string().contains(
                "the argument '--requires-ack' cannot be used with '--task-id <TASK_ID>'"
            )
        );
    }

    #[test]
    fn cli_accepts_from_json_without_a_positional_recipient() {
        crate::commands::Cli::try_parse_from(["atm", "send", "--from-json"])
            .expect("--from-json alone must parse without a positional recipient");
    }

    #[test]
    fn cli_requires_a_positional_recipient_without_from_json() {
        crate::commands::Cli::try_parse_from(["atm", "send"])
            .expect_err("`to` remains required unless --from-json is set");
    }

    #[test]
    fn cli_accepts_full_from_assertion_and_rejects_mutually_exclusive_overrides() {
        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "hello",
            "--from",
            "sender-a@test-team",
        ])
        .expect("full --from address parses");

        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "hello",
            "--from",
            "sender-a@test-team",
            "--as",
            "sender-a",
        ])
        .expect_err("--from is mutually exclusive with --as");

        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "hello",
            "--from",
            "sender-a@test-team",
            "--chat-id",
            "1234",
        ])
        .expect_err("--from is mutually exclusive with --chat-id");
    }

    #[test]
    fn cli_rejects_from_json_combined_with_a_positional_recipient() {
        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "--from-json",
        ])
        .expect_err("--from-json conflicts with the positional recipient (M13)");
    }

    #[test]
    fn cli_rejects_from_json_combined_with_stdin() {
        crate::commands::Cli::try_parse_from(["atm", "send", "--from-json", "--stdin"])
            .expect_err("--from-json conflicts with --stdin (M13)");
    }

    #[test]
    fn cli_rejects_from_json_combined_with_file() {
        crate::commands::Cli::try_parse_from(["atm", "send", "--from-json", "--file", "note.md"])
            .expect_err("--from-json conflicts with --file (M13)");
    }

    #[test]
    fn cli_rejects_from_json_combined_with_template() {
        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "--from-json",
            "--template",
            "notice.j2",
        ])
        .expect_err("--from-json conflicts with --template (M13)");
    }

    #[test]
    fn cli_rejects_from_json_combined_with_env_prefix() {
        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "--from-json",
            "--env-prefix",
            "ATM_",
        ])
        .expect_err("--from-json conflicts with --env-prefix (M13)");
    }

    #[test]
    fn cli_accepts_repeated_attach_flags() {
        let parsed = crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "hello",
            "--attach",
            "report.pdf",
            "--attach",
            "notes.txt",
        ])
        .expect("--attach must be repeatable");
        let crate::commands::Command::Send(command) = parsed.command else {
            panic!("expected the send subcommand");
        };
        assert_eq!(
            command.attach,
            vec![PathBuf::from("report.pdf"), PathBuf::from("notes.txt")]
        );
    }

    #[test]
    fn cli_rejects_attach_combined_with_template() {
        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "--attach",
            "report.pdf",
            "--template",
            "notice.j2",
        ])
        .expect_err("--attach conflicts with --template");
    }

    #[test]
    fn send_task_complete_requires_task_id() {
        crate::commands::Cli::try_parse_from([
            "atm",
            "send",
            "recipient-a@test-team",
            "--task-complete",
            "--stdin",
        ])
        .expect_err("task completion requires a task id");
    }

    #[test]
    #[serial(env)]
    fn build_request_maps_task_complete_to_the_canonical_send_request() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some(ROLE_TEAM_LEAD)),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);
        let mut command = send_command("recipient-a@test-team", None);
        command.task_id = Some("t-42".parse().expect("task id"));
        command.task_complete = true;

        let request = command
            .build_request(".".into(), ".".into())
            .expect("request");

        assert_eq!(request.task_id.as_ref().map(TaskId::as_str), Some("t-42"));
        assert_eq!(
            request.task_op,
            Some(TaskOp::Close {
                outcome: TaskCloseOutcome::Completed,
                reason: None,
            })
        );
        assert_eq!(request.task_complete, None);
    }

    #[test]
    #[serial(env)]
    fn full_from_must_match_authenticated_agent_and_resolved_team() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some(TEST_SENDER)),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);

        let mut matching = send_command("recipient-a@test-team", None);
        matching.from = Some(format!("{TEST_SENDER}@{TEST_TEAM}"));
        matching
            .build_request(".".into(), ".".into())
            .expect("matching assertion");

        for value in [
            "sender-a".to_string(),
            "other-agent@test-team".to_string(),
            "sender-a@other-team".to_string(),
            "sender-a:1234@test-team".to_string(),
            "sender-a@test-team.example-host".to_string(),
            "sender-a@tool".to_string(),
        ] {
            let mut command = send_command("recipient-a@test-team", None);
            command.from = Some(value.clone());
            let error = command
                .build_request(".".into(), ".".into())
                .expect_err("sender assertion must not select or impersonate a sender");
            assert!(
                error.to_string().contains("--from"),
                "expected --from validation for {value}, got {error}"
            );
        }
    }

    #[test]
    #[serial(env)]
    fn full_from_may_equal_an_authenticated_tool_team_caller() {
        let _env =
            EnvGuard::set_many([("ATM_IDENTITY", Some("atm-bd")), ("ATM_TEAM", Some("tool"))]);
        let mut matching = send_command("recipient-a", None);
        matching.team = Some("tool".to_string());
        matching.from = Some("atm-bd@tool".to_string());
        matching
            .build_request(".".into(), ".".into())
            .expect("ADR-066 D4: --from equal to the authenticated tool-team caller");

        let mut mismatched = send_command("recipient-a", None);
        mismatched.team = Some("tool".to_string());
        mismatched.from = Some("other@tool".to_string());
        let error = mismatched
            .build_request(".".into(), ".".into())
            .expect_err("--from may not assert a different @tool sender");
        assert!(error.to_string().contains("--from"));
    }

    #[test]
    #[serial(env)]
    fn full_from_must_match_explicitly_resolved_team() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some(TEST_SENDER)),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);
        let mut command = send_command("recipient-a@test-team", None);
        command.team = Some("other-team".to_string());
        command.from = Some(format!("{TEST_SENDER}@{TEST_TEAM}"));

        let error = command
            .build_request(".".into(), ".".into())
            .expect_err("--from must match the resolved --team");
        assert!(error.to_string().contains("--from"));
    }

    #[test]
    #[serial(env)]
    fn send_alias_builds_identical_write_request_to_task_command() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some(ROLE_TEAM_LEAD)),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);
        let task_id: TaskId = "T1".parse().expect("task id");

        let mut assign_alias = send_command("recipient-a@test-team", None);
        assign_alias.task_id = Some(task_id.clone());
        let alias_assign = assign_alias
            .build_request_with_mode(".".into(), ".".into(), NudgeMode::Immediate, None)
            .expect("alias assignment");
        let task_assign = SendCommand::for_task(TaskSendOptions {
            to: "recipient-a@test-team".to_string(),
            message: Some("hello".to_string()),
            team: Some(TEST_TEAM.to_string()),
            actor: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            task_id: Some(task_id.clone()),
            json: false,
        })
        .build_request_with_mode(".".into(), ".".into(), NudgeMode::Deferred, None)
        .expect("task assignment");
        assert_eq!(alias_assign.nudge_mode, NudgeMode::Immediate);
        assert_eq!(task_assign.nudge_mode, NudgeMode::Immediate);
        assert_eq!(
            serde_json::to_vec(&alias_assign).expect("serialize alias assignment"),
            serde_json::to_vec(&task_assign).expect("serialize task assignment")
        );

        let mut close_alias = send_command("recipient-a@test-team", None);
        close_alias.task_id = Some(task_id.clone());
        close_alias.task_complete = true;
        let alias_close = close_alias
            .build_request(".".into(), ".".into())
            .expect("alias close");
        let task_close = SendCommand::for_task(TaskSendOptions {
            to: "recipient-a@test-team".to_string(),
            message: Some("hello".to_string()),
            team: Some(TEST_TEAM.to_string()),
            actor: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            task_id: None,
            json: false,
        })
        .build_task_close_request(
            ".".into(),
            ".".into(),
            task_id,
            TaskCloseOutcome::Completed,
            None,
        )
        .expect("task close");
        assert_eq!(alias_close.nudge_mode, NudgeMode::Immediate);
        assert_eq!(task_close.nudge_mode, NudgeMode::Immediate);
        assert_eq!(
            serde_json::to_vec(&alias_close).expect("serialize alias close"),
            serde_json::to_vec(&task_close).expect("serialize task close")
        );
    }

    #[test]
    #[serial(env)]
    fn send_builder_rejects_nonlocal_task_target() {
        for target in ["recipient-a@other-team", "recipient-a@test-team.127.0.0.1"] {
            let mut request = atm_core::send::SendRequest::new(
                ".".into(),
                ".".into(),
                ROLE_TEAM_LEAD.parse().expect("caller"),
                target,
                TEST_TEAM.parse().expect("team"),
                SendMessageSource::Inline("task".to_string()),
                None,
                true,
                Some("T1".parse().expect("task id")),
                false,
            )
            .expect("request shape");
            let error = atm_core::send::validate_task_request(&mut request)
                .expect_err("non-local task target must fail before execution");
            assert!(error.to_string().contains("local-team only"), "{error:#}");
        }
    }

    #[test]
    fn send_task_complete_refuses_daemon_below_1_5_0() {
        let verdict = ResponseEnvelope::CompatibilityVerdict(CompatibilityVerdict::Compatible {
            daemon_release: ReleaseVersion::parse("1.5.11").expect("release"),
            daemon_schema_version: 1,
            daemon_http_api_version: HttpApiVersion::parse("1.4.0").expect("HTTP API"),
        });

        let error = require_task_op_compatibility(verdict)
            .expect_err("a 1.4 daemon cannot decode typed task operations");
        assert_eq!(
            error.code(),
            atm_error::ATM_CLIENT_DAEMON_VERSION_INCOMPATIBLE
        );
        assert!(error.message().contains("1.5.0"));
        assert!(error.message().contains("1.4.0"));
    }

    #[test]
    #[serial(env)]
    fn send_task_id_alias_refuses_daemon_below_1_5_0() {
        let _env = EnvGuard::set_many([("ATM_IDENTITY", Some(ROLE_TEAM_LEAD))]);
        let task_id: TaskId = "T1".parse().expect("task id");
        let request = SendCommand::for_task(TaskSendOptions {
            to: "recipient-a@test-team".to_string(),
            message: Some("assignment".to_string()),
            team: Some(TEST_TEAM.to_string()),
            actor: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            task_id: Some(task_id),
            json: false,
        })
        .build_request_with_mode(".".into(), ".".into(), NudgeMode::Deferred, None)
        .expect("task assignment request");

        assert!(request.task_id.is_some());
        let verdict = ResponseEnvelope::CompatibilityVerdict(CompatibilityVerdict::Compatible {
            daemon_release: ReleaseVersion::parse("1.5.11").expect("release"),
            daemon_schema_version: 1,
            daemon_http_api_version: HttpApiVersion::parse("1.4.0").expect("HTTP API"),
        });
        let error = require_task_op_compatibility(verdict)
            .expect_err("a 1.4 daemon cannot decode task-id alias assignments");
        assert_eq!(
            error.code(),
            atm_error::ATM_CLIENT_DAEMON_VERSION_INCOMPATIBLE
        );
        assert!(error.message().contains("1.5.0"));
    }

    #[test]
    #[serial(env)]
    fn build_request_rejects_invalid_target_before_core() {
        let _env = EnvGuard::set_many([("ATM_IDENTITY", Some(ROLE_TEAM_LEAD))]);
        let command = SendCommand {
            to: Some("../evil".to_string()),
            message: Some("hello".to_string()),
            team: Some(TEST_TEAM.to_string()),
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };

        let error = command
            .build_request(".".into(), ".".into())
            .expect_err("invalid target");

        assert!(error.to_string().contains("agent name"));
    }

    #[test]
    fn validation_errors_retain_their_actionable_recovery() {
        let command = SendCommand {
            to: Some("recipient@test-team".to_string()),
            message: Some("hello".to_string()),
            team: None,
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: Some(PathBuf::from("message.txt")),
            stdin: true,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };
        let error = command
            .build_message_source(
                input::default_message_max_bytes(),
                std::path::Path::new("."),
                None,
            )
            .expect_err("invalid sources");
        assert!(
            atm_error::render(
                error
                    .downcast_ref::<sc_error::Error>()
                    .expect("typed validation error")
            )
            .contains("Choose exactly one message source")
        );
    }

    #[test]
    fn build_message_source_rejects_conflicting_input_flags() {
        let stdin_and_file = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: None,
            team: None,
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: Some(PathBuf::from("message.md")),
            stdin: true,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };
        let stdin_and_message = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: Some("hello".to_string()),
            team: None,
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: None,
            stdin: true,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };

        let file_error = stdin_and_file
            .build_message_source(
                input::default_message_max_bytes(),
                std::path::Path::new("."),
                None,
            )
            .expect_err("stdin/file conflict");
        let message_error = stdin_and_message
            .build_message_source(
                input::default_message_max_bytes(),
                std::path::Path::new("."),
                None,
            )
            .expect_err("stdin/message conflict");

        assert!(
            atm_error::render(
                file_error
                    .downcast_ref::<sc_error::Error>()
                    .expect("typed validation error")
            )
            .contains(
                "Choose exactly one message source: either pass `--stdin` or `--file <path>`"
            )
        );
        assert!(atm_error::render(message_error.downcast_ref::<sc_error::Error>().expect("typed validation error")).contains(
            "Choose exactly one message source: either pass `--stdin` or provide positional message text"
        ));
    }

    #[test]
    fn build_message_source_requires_one_input_channel() {
        let command = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: None,
            team: None,
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };

        let error = command
            .build_message_source(
                input::default_message_max_bytes(),
                std::path::Path::new("."),
                None,
            )
            .expect_err("missing message");

        assert!(atm_error::render(error.downcast_ref::<sc_error::Error>().expect("typed validation error")).contains(
            "Pass positional message text, `--file <path>`, `--stdin`, or `--attach <path>` before retrying `atm send`."
        ));
    }

    #[test]
    #[serial(env)]
    fn template_path_is_resolved_from_the_command_invocation_directory() {
        let _env = EnvGuard::set_many([("ATM_IDENTITY", Some(ROLE_TEAM_LEAD))]);
        let tempdir = TempDir::new().expect("tempdir");
        let template_dir = tempdir.path().join("templates");
        std::fs::create_dir_all(&template_dir).expect("template directory");
        std::fs::write(template_dir.join("notice.j2"), "hello {{ name }}")
            .expect("template fixture");
        let mut command = send_command("recipient-a@test-team", None);
        command.message = None;
        command.template = Some(PathBuf::from("templates/notice.j2"));
        command.var = vec!["name=Rand".to_string()];

        let source = command
            .build_message_source(input::default_message_max_bytes(), tempdir.path(), None)
            .expect("template source");

        let SendMessageSource::Template(source) = source else {
            panic!("expected template source");
        };
        assert_eq!(
            source.canonical_template_path,
            std::fs::canonicalize(template_dir.join("notice.j2")).expect("canonical path")
        );
        assert_eq!(
            source.explicit_values.get("name"),
            Some(&serde_json::Value::String("Rand".to_string()))
        );
    }

    #[test]
    fn template_source_rejects_plain_message_and_invalid_classification() {
        let mut conflict = send_command("recipient-a@test-team", None);
        conflict.template = Some(PathBuf::from("notice.j2"));
        let error = conflict
            .build_message_source(input::default_message_max_bytes(), Path::new("."), None)
            .expect_err("template and positional message conflict");
        assert!(
            error
                .to_string()
                .contains("--template is mutually exclusive")
        );

        let error = super::validate_classification(&Some("Uppercase".to_string()), &[], &None)
            .expect_err("classification must be normalized");
        let error = error
            .downcast_ref::<sc_error::Error>()
            .expect("typed ATM error");
        assert_eq!(error.code(), atm_error::TEMPLATE_CLASSIFICATION_INVALID);
    }

    // -- decision-(d) attachment-note composition (AC2: "message text names
    // the landed path") --

    #[test]
    fn combine_message_with_attachment_note_joins_both_when_present() {
        let combined = super::combine_message_with_attachment_note(
            Some("hello".to_string()),
            Some("Attached files (on this host):\n- /tmp/report.pdf"),
        );
        assert_eq!(
            combined.as_deref(),
            Some("hello\n\nAttached files (on this host):\n- /tmp/report.pdf")
        );
    }

    #[test]
    fn combine_message_with_attachment_note_passes_through_message_alone() {
        assert_eq!(
            super::combine_message_with_attachment_note(Some("hello".to_string()), None).as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn combine_message_with_attachment_note_passes_through_note_alone() {
        assert_eq!(
            super::combine_message_with_attachment_note(None, Some("note text")).as_deref(),
            Some("note text")
        );
    }

    #[test]
    fn combine_message_with_attachment_note_is_none_when_both_absent() {
        assert_eq!(
            super::combine_message_with_attachment_note(None, None),
            None
        );
    }

    #[test]
    fn build_message_source_uses_the_attachment_note_alone_when_no_other_source_given() {
        let mut command = send_command("recipient-a@test-team", None);
        command.message = None;
        let source = command
            .build_message_source(
                input::default_message_max_bytes(),
                Path::new("."),
                Some("Attached files (on this host):\n- /tmp/report.pdf"),
            )
            .expect("--attach alone is a valid message source");
        match source {
            SendMessageSource::Inline(text) => {
                assert_eq!(text, "Attached files (on this host):\n- /tmp/report.pdf");
            }
            other => panic!("expected inline message source, got {other:?}"),
        }
    }

    #[test]
    fn build_message_source_appends_the_attachment_note_to_positional_text() {
        let command = send_command("recipient-a@test-team", None);
        let source = command
            .build_message_source(
                input::default_message_max_bytes(),
                Path::new("."),
                Some("Attached files (on this host):\n- /tmp/report.pdf"),
            )
            .expect("attach note combines with positional text");
        match source {
            SendMessageSource::Inline(text) => {
                assert_eq!(
                    text,
                    "hello\n\nAttached files (on this host):\n- /tmp/report.pdf"
                );
            }
            other => panic!("expected inline message source, got {other:?}"),
        }
    }

    #[test]
    fn build_message_source_appends_the_attachment_note_to_file_message() {
        let mut command = send_command("recipient-a@test-team", None);
        command.message = None;
        command.file = Some(PathBuf::from("incident.md"));
        let source = command
            .build_message_source(
                input::default_message_max_bytes(),
                Path::new("."),
                Some("Attached files (on this host):\n- /tmp/report.pdf"),
            )
            .expect("attach note combines with a --file source's optional note");
        match source {
            SendMessageSource::File { path, message } => {
                assert_eq!(path, PathBuf::from("incident.md"));
                assert_eq!(
                    message.as_deref(),
                    Some("Attached files (on this host):\n- /tmp/report.pdf")
                );
            }
            other => panic!("expected file message source, got {other:?}"),
        }
    }

    #[test]
    #[serial(env)]
    fn classification_is_available_for_an_ordinary_send() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some(ROLE_TEAM_LEAD)),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);
        let mut command = send_command("recipient-a@test-team", None);
        command.category = Some("assignment".to_owned());
        command.tag = vec!["phase-an,dev".to_owned()];
        command.content_format = Some("text.markdown".to_owned());

        let request = command
            .build_request(".".into(), ".".into())
            .expect("ordinary classified request");

        assert_eq!(
            request.classification.category.as_deref(),
            Some("assignment")
        );
        assert_eq!(request.classification.tags, ["phase-an", "dev"]);
        assert_eq!(
            request.classification.content_format.as_deref(),
            Some("text.markdown")
        );
    }

    #[test]
    #[serial(env)]
    fn build_request_preserves_cli_send_options() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some(ROLE_TEAM_LEAD)),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);
        let command = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: Some("hello from send".to_string()),
            team: Some(TEST_TEAM.to_string()),
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: Some("summary".to_string()),
            requires_ack: true,
            task_id: Some("TASK-42".parse().expect("task id")),
            task_complete: false,
            dry_run: true,
            json: true,
            attach: Vec::new(),
            from_json: false,
        };
        let tempdir = TempDir::new().expect("tempdir");

        let request = command
            .build_request(tempdir.path().join("home"), tempdir.path().join("cwd"))
            .expect("request");

        assert_eq!(Some(request.caller_identity.as_str()), Some(ROLE_TEAM_LEAD));
        assert_eq!(Some(request.caller_team.as_str()), Some(TEST_TEAM));
        assert_eq!(request.summary_override.as_deref(), Some("summary"));
        assert!(request.requires_ack);
        assert_eq!(
            request.task_id.as_ref().map(|value| value.as_str()),
            Some("TASK-42")
        );
        assert!(request.dry_run);
        assert_eq!(
            request.to.expect("destination").to_string(),
            "recipient-a@test-team"
        );
        match request.message_source {
            SendMessageSource::Inline(message) => assert_eq!(message, "hello from send"),
            other => panic!("expected inline message source, got {other:?}"),
        }
    }

    #[test]
    #[serial(env)]
    fn build_request_uses_environment_when_overrides_are_absent() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some("sender-a")),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);
        let command = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: Some("hello".to_string()),
            team: None,
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };

        let request = command
            .build_request(".".into(), ".".into())
            .expect("request");

        assert_eq!(request.caller_identity.as_str(), "sender-a");
        assert_eq!(request.caller_team.as_str(), TEST_TEAM);
    }

    #[test]
    #[serial(env)]
    fn chat_id_and_equivalent_as_construct_the_same_caller() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some(TEST_SENDER)),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);
        let base = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: Some("hello".to_string()),
            team: None,
            host: None,
            chat_id: Some("1234".to_string()),
            actor: None,
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };
        let explicit = SendCommand {
            chat_id: None,
            actor: Some(format!("{TEST_SENDER}:1234")),
            ..base
        };

        let shorthand = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: Some("hello".to_string()),
            team: None,
            host: None,
            chat_id: Some("1234".to_string()),
            actor: None,
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        }
        .build_request(".".into(), ".".into())
        .expect("shorthand request");
        let explicit = explicit
            .build_request(".".into(), ".".into())
            .expect("explicit request");

        assert_eq!(shorthand.caller_identity, explicit.caller_identity);
        assert_eq!(shorthand.caller_chat_id, explicit.caller_chat_id);
        assert_eq!(shorthand.caller_chat_id.unwrap().as_str(), "1234");
    }

    #[test]
    #[serial(env)]
    fn build_request_rejects_as_for_a_different_base_agent() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some(TEST_SENDER)),
            ("ATM_TEAM", Some(TEST_TEAM)),
        ]);
        let command = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: Some("hello".to_string()),
            team: None,
            host: None,
            chat_id: None,
            actor: Some(format!("{TEST_SENDER}-other:1234")),
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };

        let error = command
            .build_request(".".into(), ".".into())
            .expect_err("different agent must be rejected");
        assert!(error.to_string().contains("same base agent"));
    }

    #[test]
    #[serial(env)]
    fn build_request_uses_environment_identity_even_with_team_override() {
        let _env = EnvGuard::set_many([
            ("ATM_IDENTITY", Some("env-sender")),
            ("ATM_TEAM", Some("env-team")),
        ]);
        let command = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: Some("hello".to_string()),
            team: Some(TEST_TEAM.to_string()),
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: None,
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };

        let request = command
            .build_request(".".into(), ".".into())
            .expect("request");

        assert_eq!(request.caller_identity.as_str(), "env-sender");
        assert_eq!(request.caller_team.as_str(), TEST_TEAM);
    }

    #[test]
    #[serial(env)]
    fn build_request_supports_file_with_trailing_inline_note() {
        let _env = EnvGuard::set_many([("ATM_IDENTITY", Some(ROLE_TEAM_LEAD))]);
        let command = SendCommand {
            to: Some("recipient-a@test-team".to_string()),
            message: Some("note".to_string()),
            team: Some(TEST_TEAM.to_string()),
            host: None,
            chat_id: None,
            actor: None,
            from: None,
            file: Some(PathBuf::from("incident.md")),
            stdin: false,
            template: None,
            vars: None,
            var: Vec::new(),
            env_prefix: None,
            category: None,
            tag: Vec::new(),
            content_format: None,
            summary: None,
            requires_ack: false,
            task_id: None,
            task_complete: false,
            dry_run: false,
            json: false,
            attach: Vec::new(),
            from_json: false,
        };
        let tempdir = TempDir::new().expect("tempdir");

        let request = command
            .build_request(tempdir.path().join("home"), tempdir.path().join("cwd"))
            .expect("request");

        match request.message_source {
            SendMessageSource::File { path, message } => {
                assert_eq!(path, PathBuf::from("incident.md"));
                assert_eq!(message.as_deref(), Some("note"));
            }
            other => panic!("expected file message source, got {other:?}"),
        }
    }

    #[test]
    fn fan_out_result_json_reports_delivered_and_not_delivered_by_recipient_id() {
        let report = fan_out_result_json(
            &["a@team".to_string(), "b@team".to_string()],
            &["c@team".to_string()],
        );
        assert_eq!(
            report,
            serde_json::json!({
                "delivered": ["a@team", "b@team"],
                "not_delivered": ["c@team"],
            })
        );
    }

    // -- `--from-json` multi-recipient fan-out integration test (decision
    // (g)): a real, storage-backed `CliComposition::send` (no live daemon
    // process) with mid-batch failure. --

    /// Minimal roster/team fixture for the fan-out integration test, mirrors
    /// `crate::composition::tests::LoopbackFixture`'s seeding shape (that
    /// fixture is private to `composition.rs`'s own test module and cannot
    /// be reused directly from this sibling module). Unix-only: its sole
    /// consumer, the fan-out integration test below, exercises a real
    /// `#!/bin/sh` transfer-script invocation with no Windows equivalent --
    /// gating the fixture itself (not just that test) avoids `dead_code` on
    /// non-unix targets.
    #[cfg(unix)]
    struct FanOutFixture {
        _env_guard: EnvGuard,
        _runtime_guard: atm_runtime_test_support::SqliteRuntimeGuard,
        _tempdir: TempDir,
        home_dir: PathBuf,
        current_dir: PathBuf,
    }

    #[cfg(unix)]
    impl FanOutFixture {
        fn new(recipients: &[&str]) -> Self {
            let tempdir = TempDir::new().expect("tempdir");
            let home_dir = tempdir.path().to_path_buf();
            let current_dir = tempdir.path().join("cwd");
            std::fs::create_dir_all(&current_dir).expect("cwd");
            std::fs::write(
                current_dir.join(".atm.toml"),
                "[atm]
",
            )
            .expect("fixture atm config");
            let env_guard = EnvGuard::set_many([
                (
                    "ATM_HOME",
                    Some(home_dir.to_str().expect("utf8 tempdir path")),
                ),
                ("HOME", Some(home_dir.to_str().expect("utf8 tempdir path"))),
            ]);
            let runtime_guard =
                atm_runtime_test_support::install_isolated_sqlite_runtime(&home_dir);

            let team_dir = home_dir.join(".claude").join("teams").join(TEST_TEAM);
            std::fs::create_dir_all(team_dir.join("inboxes")).expect("inboxes dir");
            let mut members = vec![atm_core::schema::AgentMember::with_name(
                TEST_SENDER.parse().expect("sender"),
            )];
            for recipient in recipients {
                members.push(atm_core::schema::AgentMember::with_name(
                    recipient.parse().expect("recipient"),
                ));
            }
            let config = atm_core::schema::TeamConfig {
                members,
                ..Default::default()
            };
            std::fs::write(
                team_dir.join("config.json"),
                serde_json::to_vec(&config).expect("team config"),
            )
            .expect("write team config");

            let team: TeamName = TEST_TEAM.parse().expect("team");
            let assembly = atm_runtime_test_support::open_isolated_sqlite_boundary(&home_dir)
                .expect("sqlite db");
            let roster_store = assembly.shared_roster_store_arc();
            let mut roster_members = vec![Self::roster_entry(&team, TEST_SENDER)];
            for recipient in recipients {
                roster_members.push(Self::roster_entry(&team, recipient));
            }
            roster_store
                .save_roster(&atm_storage::RosterSnapshot {
                    team_name: team.clone(),
                    members: roster_members.clone(),
                    refreshed_at: None,
                })
                .expect("seed roster");

            Self {
                _env_guard: env_guard,
                _runtime_guard: runtime_guard,
                _tempdir: tempdir,
                home_dir,
                current_dir,
            }
        }

        fn roster_entry(team: &TeamName, agent: &str) -> atm_core::boundary::RosterEntry {
            atm_core::boundary::RosterEntry {
                harness_session: None,
                team_name: team.clone(),
                agent_name: agent.parse().expect("agent"),
                member_kind: atm_core::boundary::RosterMemberKind::Permanent,
                harness: atm_core::boundary::RosterHarness::ClaudeCode,
                agent_type: atm_core::schema::AgentType::default(),
                model: atm_core::types::ModelName::default(),
                recipient_pane_id: None,
                metadata_json: serde_json::Map::new(),
            }
        }

        /// Writes a real, owner-secured `~/.atm/transfer/<host>` stub script
        /// (under this fixture's `HOME` override) that stages `attach_name`
        /// into a real directory and prints it on stdout -- exercising the
        /// production `resolve_transfer_script`/`invoke_transfer_script`
        /// path exactly as a real cross-host transfer would. Unix-only: the
        /// stub script is a `#!/bin/sh` script invoked directly, which has
        /// no Windows equivalent (see the paired `#[cfg(unix)]` test below).
        #[cfg(unix)]
        fn write_remote_transfer_script(&self, host: &str, attach_name: &str) -> PathBuf {
            use std::os::unix::fs::PermissionsExt;

            let transfer_root = self.home_dir.join(".atm").join("transfer");
            std::fs::create_dir_all(&transfer_root).expect("transfer root");
            std::fs::set_permissions(&transfer_root, std::fs::Permissions::from_mode(0o700))
                .expect("secure transfer root");
            let landed_dir = self.home_dir.join("remote-landed");
            std::fs::create_dir_all(&landed_dir).expect("landed dir");
            let script_path = transfer_root.join(host);
            let script_body = format!(
                "#!/bin/sh\ncp \"$3\" {}/{attach_name}\necho {}\n",
                landed_dir.display(),
                landed_dir.display()
            );
            std::fs::write(&script_path, script_body).expect("write stub script");
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
                .expect("chmod stub script");
            landed_dir
        }

        fn write_attach_file(&self, name: &str, contents: &[u8]) -> PathBuf {
            let path = self._tempdir.path().join(name);
            std::fs::write(&path, contents).expect("write attach source");
            path
        }

        fn inbox_contains(&self, agent: &str, text_fragment: &str) -> bool {
            let assembly = atm_runtime_test_support::open_isolated_sqlite_boundary(&self.home_dir)
                .expect("sqlite db");
            let mail_store = assembly.message_store_arc();
            let team: TeamName = TEST_TEAM.parse().expect("team");
            let agent_name: atm_core::types::AgentName = agent.parse().expect("agent");
            mail_store
                .list_messages(&atm_storage::MessageQuery {
                    team,
                    agent: agent_name,
                    sender: None,
                    task_id: None,
                    limit: None,
                })
                .expect("mailbox rows")
                .into_iter()
                .any(|message| message.envelope.text.contains(text_fragment))
        }
    }

    /// Decision (g): a transfer or send failure for recipient N aborts every
    /// remaining not-yet-attempted recipient. Recipient 1 (remote, real
    /// transfer-script invocation) is delivered; recipient 2 is a
    /// same-host, self-addressed recipient that the canonical writer's
    /// self-send guard always rejects (a deterministic, real send-layer
    /// failure -- not a stub); recipient 3 is never attempted. Remote
    /// staged bytes from recipient 1's successful transfer are asserted to
    /// still exist afterward: this sprint ships no rollback machinery.
    /// Unix-only: exercises a real `#!/bin/sh` transfer-script invocation
    /// via [`FanOutFixture::write_remote_transfer_script`], which has no
    /// Windows equivalent.
    #[cfg(unix)]
    #[tokio::test]
    #[serial(env)]
    async fn from_json_fan_out_aborts_remaining_recipients_after_a_mid_batch_failure() {
        let fixture = FanOutFixture::new(&["remote-recipient", "never-recipient"]);
        let landed_dir = fixture.write_remote_transfer_script("stub-host", "report.pdf");
        let attach_file = fixture.write_attach_file("report.pdf", b"pdf-bytes");

        let composition_observability = CliObservability::fallback();
        let transport =
            std::sync::Arc::new(atm_core::transport::testing::LoopbackClientTransport::new(
                std::sync::Arc::new(atm_core::observability::NullObservability),
            ));
        let composition = crate::composition::CliComposition::from_loopback_transport(
            transport,
            &composition_observability,
        );

        let caller_context = atm_core::caller_context::CallerContext {
            caller_identity: TEST_SENDER.parse().expect("caller"),
            caller_chat_id: None,
            caller_team: TEST_TEAM.parse().expect("team"),
            activity_observation: None,
        };

        let remote_address: atm_core::address::AgentAddress =
            format!("remote-recipient@{TEST_TEAM}.stub-host")
                .parse()
                .expect("remote address");
        let self_address: atm_core::address::AgentAddress = format!("{TEST_SENDER}@{TEST_TEAM}")
            .parse()
            .expect("self address");
        let never_address: atm_core::address::AgentAddress = format!("never-recipient@{TEST_TEAM}")
            .parse()
            .expect("never address");

        let recipients = vec![
            FanOutRecipient {
                member_id: format!("remote-recipient@{TEST_TEAM}"),
                address: remote_address,
                locality: RecipientLocality::Remote("stub-host".parse().expect("host")),
            },
            FanOutRecipient {
                member_id: format!("{TEST_SENDER}@{TEST_TEAM}"),
                address: self_address,
                locality: RecipientLocality::SameHost,
            },
            FanOutRecipient {
                member_id: format!("never-recipient@{TEST_TEAM}"),
                address: never_address,
                locality: RecipientLocality::SameHost,
            },
        ];

        let mut command = send_command("placeholder@test-team", None);
        command.attach = vec![attach_file];
        let picker_output = atm_core::send_to::PickerOutput {
            schema_version: 1,
            recipients: Vec::new(),
            note: Some("fan-out test".to_string()),
        };
        let atm_temp_dir = fixture.home_dir.join("atm-temp");
        let env = atm_core::test_support::FakeEnvSource::new([(
            "ATM_TEMP",
            Some(atm_temp_dir.to_str().expect("utf8")),
        )]);
        let atm_temp = atm_core::atm_temp::resolve_atm_temp(&env).expect("atm_temp resolves");

        let (delivered, not_delivered, failure) = command
            .send_fan_out_recipients(
                &recipients,
                &picker_output,
                &composition,
                &fixture.current_dir,
                fixture.home_dir.clone(),
                atm_core::send::NudgeMode::Immediate,
                Some(&atm_temp),
                &caller_context,
            )
            .await;

        assert_eq!(delivered, vec![format!("remote-recipient@{TEST_TEAM}")]);
        assert_eq!(
            not_delivered,
            vec![
                format!("{TEST_SENDER}@{TEST_TEAM}"),
                format!("never-recipient@{TEST_TEAM}"),
            ]
        );
        assert!(
            failure.is_some(),
            "recipient 2's self-send must abort the batch"
        );
        assert!(
            landed_dir.join("report.pdf").exists(),
            "remote staged bytes must be left in place after the aborted batch (no rollback)"
        );
        assert!(
            fixture.inbox_contains("remote-recipient", "fan-out test"),
            "recipient 1 must have actually received its message"
        );

        // The same delivered/not-delivered lists this test already asserted
        // are exactly what --json would have printed on stderr (decision
        // (g)'s partial report).
        assert_eq!(
            fan_out_result_json(&delivered, &not_delivered),
            serde_json::json!({
                "delivered": [format!("remote-recipient@{TEST_TEAM}")],
                "not_delivered": [
                    format!("{TEST_SENDER}@{TEST_TEAM}"),
                    format!("never-recipient@{TEST_TEAM}"),
                ],
            })
        );
    }
}
