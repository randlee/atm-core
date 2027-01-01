use std::path::PathBuf;

use anyhow::Result;
use atm_core::home;
use atm_core::team_admin::{
    self, AddMemberRequest, BackupRequest, ClearNudgeTemplateOverrideRequest,
    DisableNudgeTemplateOverrideRequest, RemoveMemberRequest, RestoreRequest, RestoreResult,
    SetNudgeTemplateOverrideRequest, UpdateMemberRequest,
};
use atm_daemon_bootstrap::with_default_nudge_template_override_store;
use clap::{Args, Subcommand};

use crate::commands::caller_context::{
    CallerContext, CallerContextOverrides, resolve_cli_caller_context,
};
use crate::commands::retained_roster::with_retained_roster_store;
use crate::composition::{
    AtmHomePath, CliComposition, InvocationDir, reload_running_runtime_view,
    resolve_command_runtime_context,
};
use crate::observability::CliObservability;
use crate::output;

#[derive(Debug, Args)]
/// List teams or run one team-administration subcommand.
pub struct TeamsCommand {
    #[command(subcommand)]
    command: Option<TeamsSubcommand>,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,

    /// Emit the picker member projection (ADR-055 decision (e), PRD
    /// §4.2/§5a) instead of the team-count list: per-member `{"id","name",
    /// "host","cwd","status"}`, consumed by `atm send --from-json`'s
    /// `recipients`. Only valid without a subcommand.
    #[arg(long)]
    members: bool,
}

#[derive(Debug, Subcommand)]
enum TeamsSubcommand {
    AddMember(AddMemberCommand),
    UpdateMember(UpdateMemberCommand),
    RemoveMember(RemoveMemberCommand),
    SetNudgeTemplate(SetNudgeTemplateCommand),
    DisableNudgeTemplate(DisableNudgeTemplateCommand),
    ClearNudgeTemplate(ClearNudgeTemplateCommand),
    Backup(BackupCommand),
    Restore(RestoreCommand),
}

#[derive(Debug, Args)]
struct AddMemberCommand {
    /// Team that will contain the new member.
    team: String,
    /// Name of the member to add.
    member: String,

    /// Agent type (role) to store for the member: general-purpose, plan,
    /// lead, qa, worker, architect, dev, or any other name.
    #[arg(long, visible_alias = "role", default_value = "general-purpose")]
    agent_type: String,

    /// Harness running the member: claude-code, codex-cli, gemini-cli,
    /// opencode, hermes, or python-graft.
    #[arg(long, default_value = "claude-code")]
    harness: String,

    /// Model metadata to store for the member.
    #[arg(long, default_value = "unknown")]
    model: String,

    /// ATM home directory to store for the member.
    #[arg(long = "home-dir")]
    home_dir: Option<PathBuf>,

    #[arg(long, help = "local receiver backend: tmux or herdr")]
    backend: Option<String>,

    #[arg(long, help = "tmux pane target; required for --backend tmux")]
    target: Option<String>,

    #[arg(long, help = "Herdr session name; only valid with --backend herdr")]
    session: Option<String>,

    #[arg(
        long,
        help = "durable roster alias; Herdr members use it as their live-agent target"
    )]
    alias: Option<String>,

    #[arg(
        long = "pane-id",
        help = "deprecated compatibility spelling for --backend tmux --target"
    )]
    pane_id: Option<String>,

    #[arg(
        long,
        help = "this member's registered host (ADR-055 decision (e)); used for Send-To \
                same-host/remote routing, never inferred"
    )]
    host: Option<String>,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct UpdateMemberCommand {
    /// Team containing the member to update.
    team: String,
    /// Name of the member to update.
    member: String,

    /// Replace the member's stored ATM home directory.
    #[arg(long)]
    home_dir: Option<PathBuf>,

    /// Replace the member's stored workspace root.
    #[arg(long = "workspace-root")]
    workspace_root: Option<PathBuf>,

    /// Replace the member's harness metadata.
    #[arg(long)]
    harness: Option<String>,

    /// Replace the member's agent type (role).
    #[arg(long, visible_alias = "role")]
    agent_type: Option<String>,

    /// Replace the member's model metadata.
    #[arg(long)]
    model: Option<String>,

    #[arg(long, help = "local receiver backend: tmux or herdr")]
    backend: Option<String>,

    #[arg(long, help = "tmux pane target; required for --backend tmux")]
    target: Option<String>,

    #[arg(long, help = "Herdr session name; only valid with --backend herdr")]
    session: Option<String>,

    #[arg(
        long,
        help = "durable roster alias; Herdr members use it as their live-agent target"
    )]
    alias: Option<String>,

    #[arg(long, help = "remove the member's durable roster alias")]
    clear_alias: bool,

    #[arg(
        long = "pane-id",
        help = "deprecated compatibility spelling for --backend tmux --target"
    )]
    pane_id: Option<String>,

    #[arg(
        long,
        help = "this member's registered host (ADR-055 decision (e)); used for Send-To \
                same-host/remote routing, never inferred"
    )]
    host: Option<String>,

    /// Most tasks this member may hold active at once (minimum 1; default 1 when never set).
    #[arg(long = "max-tasks")]
    max_tasks: Option<u32>,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct RemoveMemberCommand {
    /// Team containing the member to remove.
    team: String,
    /// Name of the member to remove.
    member: String,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct SetNudgeTemplateCommand {
    /// Team whose nudge template override to set.
    #[arg(long)]
    team: String,
    #[arg(
        long,
        help = "template kind: delivery, delivery_ack, queue, queue_ack, acknowledge, task_queued, task_ready, task_reminder, task_started, task_complete, task_closed"
    )]
    kind: String,

    /// Template body to use for the override.
    #[arg(long = "template-body")]
    template_body: String,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct DisableNudgeTemplateCommand {
    /// Team whose nudge template override to disable.
    #[arg(long)]
    team: String,
    #[arg(
        long,
        help = "template kind: delivery, delivery_ack, queue, queue_ack, acknowledge, task_queued, task_ready, task_reminder, task_started, task_complete, task_closed"
    )]
    kind: String,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ClearNudgeTemplateCommand {
    /// Team whose nudge template override to clear.
    #[arg(long)]
    team: String,
    #[arg(
        long,
        help = "template kind: delivery, delivery_ack, queue, queue_ack, acknowledge, task_queued, task_ready, task_reminder, task_started, task_complete, task_closed; retired task and acknowledge_task are accepted for deletion"
    )]
    kind: String,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct BackupCommand {
    /// Team whose roster configuration to back up.
    team: String,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct RestoreCommand {
    /// Team whose roster configuration to restore.
    team: String,

    /// Backup file to restore instead of the default backup location.
    #[arg(long)]
    from: Option<PathBuf>,

    /// Validate and display the restore without writing it.
    #[arg(long = "dry-run")]
    dry_run: bool,

    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

impl TeamsCommand {
    /// Execute the `atm teams` command.
    pub async fn run(self, observability: &CliObservability) -> Result<()> {
        let caller_context = resolve_cli_caller_context(CallerContextOverrides::default())?;
        let home_dir = home::atm_home()?;
        match self.command {
            None if self.members => {
                self.run_members_projection(caller_context, observability)
                    .await
            }
            None => {
                let outcome = with_retained_roster_store(|roster_store| {
                    team_admin::list_teams_with_roster_store(
                        roster_store,
                        caller_context.caller_team.clone(),
                    )
                })?;
                output::print_teams_result(&outcome, self.json)
            }
            Some(TeamsSubcommand::AddMember(command)) => command.run(home_dir).await,
            Some(TeamsSubcommand::UpdateMember(command)) => {
                command.run(home_dir, caller_context).await
            }
            Some(TeamsSubcommand::RemoveMember(command)) => command.run(caller_context).await,
            Some(TeamsSubcommand::SetNudgeTemplate(command)) => command.run(caller_context).await,
            Some(TeamsSubcommand::DisableNudgeTemplate(command)) => {
                command.run(caller_context).await
            }
            Some(TeamsSubcommand::ClearNudgeTemplate(command)) => command.run(caller_context).await,
            Some(TeamsSubcommand::Backup(command)) => command.run(home_dir),
            Some(TeamsSubcommand::Restore(command)) => command.run(home_dir).await,
        }
    }

    /// Executes `atm teams --members` (ADR-055 decision (e), PRD §4.2/§5a):
    /// projects the roster's registered `host` metadata and each member's
    /// live runtime state into the picker-consumable shape `atm send
    /// --from-json` expects its `recipients` array to name.
    async fn run_members_projection(
        self,
        caller_context: CallerContext,
        observability: &CliObservability,
    ) -> Result<()> {
        let json = self.json;
        let current_dir = home::command_invocation_dir()?;
        let team = caller_context.caller_team.clone();
        let outcome = with_retained_roster_store(|roster_store| {
            team_admin::list_members_with_roster_store(
                roster_store,
                atm_core::team_admin::MembersQuery {
                    team: team.clone(),
                    caller_identity: Some(caller_context.caller_identity.clone()),
                    live_cwd: Some(current_dir),
                },
            )
        })?;
        let runtime_status = match self.runtime_status(&team, observability).await {
            Ok(status) => Some(status),
            Err(error) => {
                tracing::warn!(
                    event = "picker_runtime_status_unavailable",
                    team = %team,
                    error = %error.downcast_ref::<sc_error::Error>().map_or_else(|| error.to_string(), atm_error::render),
                    "runtime status unavailable; emitting roster with explicit unavailable state"
                );
                None
            }
        };
        let projection = atm_core::build_picker_members_projection_from_runtime_status(
            &team,
            &outcome.members,
            runtime_status.as_ref(),
        );
        output::print_picker_members_projection(&projection, json)
    }

    /// Loads the daemon's runtime status snapshot. Failure is propagated: an
    /// unavailable runtime must not be misreported as an all-dead team.
    async fn runtime_status(
        &self,
        team: &atm_core::types::TeamName,
        observability: &CliObservability,
    ) -> Result<atm_core::protocol::RuntimeStatusSnapshot> {
        let (home_dir, current_dir) = resolve_command_runtime_context("teams")?;
        let query = atm_core::doctor::DoctorQuery {
            home_dir,
            current_dir,
            team_override: Some(team.clone()),
            all_teams: false,
            caller_team: atm_core::caller_context::read_cli_team_from_env_or_warn(
                "atm::teams::members::runtime",
            ),
            caller_identity: atm_core::caller_context::read_cli_identity_from_env_or_warn(
                "atm::teams::members::runtime",
            ),
            peer_http_api_version: None,
            peer_wire_security: None,
        };
        let composition = CliComposition::bootstrap(
            "teams",
            observability,
            InvocationDir::new(&query.current_dir),
            AtmHomePath::new(&query.home_dir),
        )?;
        let report = composition.doctor(query).await?;
        report
            .runtime_status
            .ok_or_else(|| anyhow::anyhow!("daemon doctor response omitted runtime status"))
    }
}

async fn reload_runtime_view() -> Result<()> {
    Ok(reload_running_runtime_view().await?)
}

impl AddMemberCommand {
    async fn run(self, atm_home_dir: PathBuf) -> Result<()> {
        let json = self.json;
        let member_home_dir = self.resolve_member_home_dir()?;
        let request = self.build_request(atm_home_dir, member_home_dir)?;
        let outcome = with_retained_roster_store(|roster_store| {
            team_admin::add_member_with_roster_store(roster_store, request)
        })?;
        reload_runtime_view().await?;
        output::print_add_member_result(&outcome, json)
    }

    fn resolve_member_home_dir(&self) -> Result<PathBuf> {
        match &self.home_dir {
            Some(path) => Ok(path.clone()),
            None => Ok(home::command_invocation_dir()?),
        }
    }

    fn build_request(
        self,
        atm_home_dir: PathBuf,
        member_home_dir: PathBuf,
    ) -> Result<AddMemberRequest> {
        let host = self.host.clone();
        let harness = self.harness.clone();
        let request = if self.backend.is_some()
            || self.target.is_some()
            || self.session.is_some()
            || self.alias.is_some()
        {
            if self.pane_id.is_some() {
                return Err(anyhow::anyhow!(
                    "--pane-id cannot be combined with --backend, --target, --session, or --alias"
                ));
            }
            AddMemberRequest::new_with_backend(
                atm_home_dir,
                &self.team,
                &self.member,
                self.agent_type,
                self.model,
                member_home_dir,
                atm_core::team_admin::BackendOptions {
                    backend: self.backend.as_deref(),
                    target: self.target.as_deref(),
                    session: self.session.as_deref(),
                    alias: self.alias.as_deref(),
                    clear_alias: false,
                },
            )
        } else {
            AddMemberRequest::new_with_backend(
                atm_home_dir,
                &self.team,
                &self.member,
                self.agent_type,
                self.model,
                member_home_dir,
                atm_core::team_admin::BackendOptions::tmux_pane(self.pane_id.as_deref()),
            )
        }?;
        request
            .with_host(host.as_deref())?
            .with_harness(Some(harness))
            .map_err(Into::into)
    }
}

impl BackupCommand {
    fn run(self, home_dir: PathBuf) -> Result<()> {
        let json = self.json;
        let request = self.build_request(home_dir)?;
        let outcome = with_retained_roster_store(|roster_store| {
            team_admin::backup_team_with_roster_store(roster_store, request)
        })?;
        if let Some(warning) = backup_skipped_warning(outcome.skipped_entries, json) {
            eprintln!("{warning}");
        }
        output::print_backup_result(&outcome, json)
    }

    fn build_request(self, home_dir: PathBuf) -> Result<BackupRequest> {
        BackupRequest::new(home_dir, &self.team).map_err(Into::into)
    }
}

fn backup_skipped_warning(skipped: usize, json: bool) -> Option<String> {
    (!json && skipped > 0)
        .then(|| format!("Warning: skipped {skipped} unreadable directory entries during backup"))
}

impl SetNudgeTemplateCommand {
    async fn run(self, caller_context: CallerContext) -> Result<()> {
        let json = self.json;
        let request = self.build_request(caller_context)?;
        let outcome = with_default_nudge_template_override_store(|override_store| {
            team_admin::set_nudge_template_override_with_store(override_store, request)
        })?;
        reload_runtime_view().await?;
        output::print_set_nudge_template_override_result(&outcome, json)
    }

    fn build_request(
        self,
        caller_context: CallerContext,
    ) -> Result<SetNudgeTemplateOverrideRequest> {
        SetNudgeTemplateOverrideRequest::new(
            caller_context.caller_team,
            &self.team,
            &self.kind,
            self.template_body,
        )
        .map_err(Into::into)
    }
}

impl DisableNudgeTemplateCommand {
    async fn run(self, caller_context: CallerContext) -> Result<()> {
        let json = self.json;
        let request = self.build_request(caller_context)?;
        let outcome = with_default_nudge_template_override_store(|override_store| {
            team_admin::disable_nudge_template_override_with_store(override_store, request)
        })?;
        reload_runtime_view().await?;
        output::print_disable_nudge_template_override_result(&outcome, json)
    }

    fn build_request(
        self,
        caller_context: CallerContext,
    ) -> Result<DisableNudgeTemplateOverrideRequest> {
        DisableNudgeTemplateOverrideRequest::new(caller_context.caller_team, &self.team, &self.kind)
            .map_err(Into::into)
    }
}

impl ClearNudgeTemplateCommand {
    async fn run(self, caller_context: CallerContext) -> Result<()> {
        let json = self.json;
        let request = self.build_request(caller_context)?;
        let outcome = with_default_nudge_template_override_store(|override_store| {
            team_admin::clear_nudge_template_override_with_store(override_store, request)
        })?;
        reload_runtime_view().await?;
        output::print_clear_nudge_template_override_result(&outcome, json)
    }

    fn build_request(
        self,
        caller_context: CallerContext,
    ) -> Result<ClearNudgeTemplateOverrideRequest> {
        ClearNudgeTemplateOverrideRequest::new(caller_context.caller_team, &self.team, &self.kind)
            .map_err(Into::into)
    }
}

impl UpdateMemberCommand {
    async fn run(self, _atm_home_dir: PathBuf, caller_context: CallerContext) -> Result<()> {
        let json = self.json;
        let request = self.build_request(caller_context)?;
        let outcome = with_retained_roster_store(|roster_store| {
            team_admin::update_member_with_roster_store(roster_store, request)
        })?;
        reload_runtime_view().await?;
        output::print_update_member_result(&outcome, json)
    }

    fn build_request(self, caller_context: CallerContext) -> Result<UpdateMemberRequest> {
        let host = self.host.clone();
        let max_tasks = self.max_tasks;
        let request = if self.backend.is_some()
            || self.target.is_some()
            || self.session.is_some()
            || self.alias.is_some()
            || self.clear_alias
        {
            if self.pane_id.is_some() {
                return Err(anyhow::anyhow!(
                    "--pane-id cannot be combined with --backend, --target, --session, or --alias"
                ));
            }
            UpdateMemberRequest::new_with_backend(
                caller_context.caller_identity,
                caller_context.caller_team,
                &self.team,
                &self.member,
                self.home_dir,
                self.workspace_root,
                self.harness,
                self.agent_type,
                self.model,
                atm_core::team_admin::BackendOptions {
                    backend: self.backend.as_deref(),
                    target: self.target.as_deref(),
                    session: self.session.as_deref(),
                    alias: self.alias.as_deref(),
                    clear_alias: self.clear_alias,
                },
            )
        } else {
            UpdateMemberRequest::new_with_backend(
                caller_context.caller_identity,
                caller_context.caller_team,
                &self.team,
                &self.member,
                self.home_dir,
                self.workspace_root,
                self.harness,
                self.agent_type,
                self.model,
                atm_core::team_admin::BackendOptions::tmux_pane(self.pane_id.as_deref()),
            )
        }?;
        request
            .with_host(host.as_deref())?
            .with_max_tasks(max_tasks)
            .map_err(Into::into)
    }
}

impl RemoveMemberCommand {
    async fn run(self, caller_context: CallerContext) -> Result<()> {
        let json = self.json;
        let request = self.build_request(caller_context)?;
        let outcome = with_retained_roster_store(|roster_store| {
            team_admin::remove_member_with_roster_store(roster_store, request)
        })?;
        reload_runtime_view().await?;
        output::print_remove_member_result(&outcome, json)
    }

    fn build_request(self, caller_context: CallerContext) -> Result<RemoveMemberRequest> {
        RemoveMemberRequest::new(
            caller_context.caller_identity,
            caller_context.caller_team,
            &self.team,
            &self.member,
        )
        .map_err(Into::into)
    }
}

impl RestoreCommand {
    async fn run(self, home_dir: PathBuf) -> Result<()> {
        let json = self.json;
        let request = self.build_request(home_dir)?;
        match with_retained_roster_store(|roster_store| {
            team_admin::restore_team_with_roster_store(roster_store, request)
        })? {
            RestoreResult::Applied(outcome) => {
                if !json && outcome.skipped_entries > 0 {
                    eprintln!(
                        "Warning: skipped {} unreadable directory entries during restore",
                        outcome.skipped_entries
                    );
                }
                reload_runtime_view().await?;
                output::print_restore_result(&outcome, json)
            }
            RestoreResult::DryRun(plan) => {
                if !json && plan.skipped_entries > 0 {
                    eprintln!(
                        "Warning: skipped {} unreadable directory entries while planning restore",
                        plan.skipped_entries
                    );
                }
                output::print_restore_plan(&plan, json)
            }
        }
    }

    fn build_request(self, home_dir: PathBuf) -> Result<RestoreRequest> {
        RestoreRequest::new(home_dir, &self.team, self.from, self.dry_run).map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use atm_core::boundary::{RosterEntry, RosterHarness, RosterMemberKind};

    use atm_core::home;
    use atm_core::schema::{AgentMember, TeamConfig};
    use atm_core::test_support::{EnvGuard, ROLE_TEAM_LEAD, TEST_SENDER, TEST_TEAM};
    use atm_runtime_test_support::{
        SQLITE_RUNTIME_PATH_ENV, install_sqlite_retained_runtime_factory,
        open_isolated_sqlite_boundary,
    };
    use serial_test::serial;
    use tempfile::TempDir;

    use super::TeamsCommand;
    use super::{
        AddMemberCommand, BackupCommand, ClearNudgeTemplateCommand, DisableNudgeTemplateCommand,
        RemoveMemberCommand, RestoreCommand, SetNudgeTemplateCommand, TeamsSubcommand,
        UpdateMemberCommand,
    };
    use crate::commands::caller_context::CallerContext;
    use crate::observability::CliObservability;

    #[test]
    fn member_options_parse_and_validate() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            teams: TeamsCommand,
        }
        for (args, expected) in [
            (
                vec![
                    "atm",
                    "add-member",
                    "team",
                    "alice",
                    "--harness",
                    "codex-cli",
                    "--role",
                    "architect",
                ],
                "architect",
            ),
            (
                vec!["atm", "update-member", "team", "alice", "--role", "dev"],
                "dev",
            ),
        ] {
            let cli = Cli::try_parse_from(args).expect("parse options");
            match cli.teams.command.expect("command") {
                TeamsSubcommand::AddMember(cmd) => {
                    assert_eq!(cmd.agent_type, expected);
                    let request = cmd
                        .build_request(".".into(), ".".into())
                        .expect("valid harness");
                    assert_eq!(request.harness, RosterHarness::CodexCli);
                }
                TeamsSubcommand::UpdateMember(cmd) => {
                    assert_eq!(cmd.agent_type.as_deref(), Some(expected))
                }
                _ => panic!("unexpected command"),
            }
        }
        let cli = Cli::try_parse_from(["atm", "add-member", "team", "alice"]).unwrap();
        let TeamsSubcommand::AddMember(cmd) = cli.teams.command.unwrap() else {
            panic!("add")
        };
        assert_eq!(
            cmd.build_request(".".into(), ".".into()).unwrap().harness,
            RosterHarness::ClaudeCode
        );
        let cli =
            Cli::try_parse_from(["atm", "add-member", "team", "alice", "--harness", "invalid"])
                .unwrap();
        let TeamsSubcommand::AddMember(cmd) = cli.teams.command.unwrap() else {
            panic!("add")
        };
        assert!(
            cmd.build_request(".".into(), ".".into())
                .unwrap_err()
                .to_string()
                .contains("harness must be one of")
        );
    }

    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
    }

    struct Fixture {
        _tempdir: TempDir,
        home_dir: PathBuf,
        current_dir: PathBuf,
    }

    struct CwdGuard {
        original: PathBuf,
    }

    impl CwdGuard {
        fn change_to(path: &std::path::Path) -> Self {
            let original = home::command_invocation_dir().expect("current dir");
            std::env::set_current_dir(path).expect("set current dir");
            Self { original }
        }
    }

    fn temp_test_path(label: &str) -> (TempDir, PathBuf) {
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join(label);
        (tempdir, path)
    }

    fn update_member_command(json: bool, home_dir: PathBuf) -> TeamsCommand {
        TeamsCommand {
            command: Some(TeamsSubcommand::UpdateMember(UpdateMemberCommand {
                team: TEST_TEAM.to_string(),
                member: TEST_SENDER.to_string(),
                home_dir: Some(home_dir),
                workspace_root: None,
                harness: Some("codex-cli".to_string()),
                agent_type: Some("worker".to_string()),
                model: Some("gpt-5".to_string()),
                backend: None,
                target: None,
                session: None,
                alias: None,
                clear_alias: false,
                pane_id: Some("%19".to_string()),
                host: None,
                max_tasks: None,
                json,
            })),
            json: false,
            members: false,
        }
    }

    fn set_nudge_template_command(json: bool, template_body: &str) -> TeamsCommand {
        TeamsCommand {
            command: Some(TeamsSubcommand::SetNudgeTemplate(SetNudgeTemplateCommand {
                team: TEST_TEAM.to_string(),
                kind: "delivery_ack".to_string(),
                template_body: template_body.to_string(),
                json,
            })),
            json: false,
            members: false,
        }
    }

    fn disable_nudge_template_command(json: bool) -> TeamsCommand {
        TeamsCommand {
            command: Some(TeamsSubcommand::DisableNudgeTemplate(
                DisableNudgeTemplateCommand {
                    team: TEST_TEAM.to_string(),
                    kind: "delivery_ack".to_string(),
                    json,
                },
            )),
            json: false,
            members: false,
        }
    }

    fn clear_nudge_template_command(json: bool) -> TeamsCommand {
        TeamsCommand {
            command: Some(TeamsSubcommand::ClearNudgeTemplate(
                ClearNudgeTemplateCommand {
                    team: TEST_TEAM.to_string(),
                    kind: "delivery_ack".to_string(),
                    json,
                },
            )),
            json: false,
            members: false,
        }
    }

    impl Drop for CwdGuard {
        fn drop(&mut self) {
            std::env::set_current_dir(&self.original).expect("restore current dir");
        }
    }

    impl Fixture {
        fn new() -> Self {
            // This test module invokes the retained roster boundary directly.
            // Install its test-only factory here so correctness never depends on
            // another unit test having initialized global runtime state first.
            install_sqlite_retained_runtime_factory();
            let tempdir = TempDir::new().expect("tempdir");
            let home_dir = tempdir.path().to_path_buf();
            let current_dir = tempdir.path().join("workspace");
            fs::create_dir_all(&current_dir).expect("workspace");
            fs::write(
                current_dir.join(".atm.toml"),
                format!("[atm]\ndefault_team = \"{TEST_TEAM}\"\n"),
            )
            .expect("config");

            let team_dir = home_dir.join(".claude").join("teams").join(TEST_TEAM);
            fs::create_dir_all(team_dir.join("inboxes")).expect("inboxes");
            fs::create_dir_all(home_dir.join(".claude").join("tasks").join(TEST_TEAM))
                .expect("tasks");
            let config = TeamConfig {
                members: vec![
                    AgentMember::with_name(ROLE_TEAM_LEAD.parse().expect("lead")),
                    AgentMember::with_name(TEST_SENDER.parse().expect("sender")),
                ],
                ..Default::default()
            };
            fs::write(
                team_dir.join("config.json"),
                serde_json::to_vec(&config).expect("team config"),
            )
            .expect("write config");
            fs::write(
                team_dir.join("inboxes").join(format!("{TEST_SENDER}.json")),
                "[]",
            )
            .expect("write inbox");
            let assembly = open_isolated_sqlite_boundary(&home_dir).expect("sqlite db");
            let team = TEST_TEAM
                .parse::<atm_core::types::TeamName>()
                .expect("team");
            let members = vec![
                RosterEntry {
                    harness_session: None,
                    team_name: team.clone(),
                    agent_name: ROLE_TEAM_LEAD.parse().expect("lead"),
                    member_kind: RosterMemberKind::Permanent,
                    harness: RosterHarness::ClaudeCode,
                    agent_type: atm_core::schema::AgentType::default(),
                    model: atm_core::types::ModelName::default(),
                    recipient_pane_id: None,
                    metadata_json: serde_json::Map::new(),
                },
                RosterEntry {
                    harness_session: None,
                    team_name: team.clone(),
                    agent_name: TEST_SENDER.parse().expect("sender"),
                    member_kind: RosterMemberKind::Permanent,
                    harness: RosterHarness::ClaudeCode,
                    agent_type: atm_core::schema::AgentType::default(),
                    model: atm_core::types::ModelName::default(),
                    recipient_pane_id: None,
                    metadata_json: serde_json::Map::new(),
                },
            ];
            assembly
                .shared_roster_store_arc()
                .save_roster(&atm_storage::RosterSnapshot {
                    team_name: team.clone(),
                    members: members.clone(),
                    refreshed_at: None,
                })
                .expect("seed roster");

            Self {
                _tempdir: tempdir,
                home_dir,
                current_dir,
            }
        }

        fn with_env_and_cwd<T>(&self, f: impl FnOnce() -> T) -> T {
            let _env = EnvGuard::set_many([
                ("ATM_HOME", Some(self.home_dir.to_str().expect("utf8"))),
                ("ATM_IDENTITY", Some(TEST_SENDER)),
                ("ATM_TEAM", Some(TEST_TEAM)),
                ("HOME", Some(self.home_dir.to_str().expect("utf8"))),
                (
                    SQLITE_RUNTIME_PATH_ENV,
                    Some(
                        self.home_dir
                            .join("runtime")
                            .join("mail.sqlite3")
                            .to_str()
                            .expect("utf8"),
                    ),
                ),
            ]);
            let _cwd = CwdGuard::change_to(&self.current_dir);
            install_sqlite_retained_runtime_factory();
            f()
        }
    }

    #[test]
    fn build_request_rejects_invalid_team_before_core() {
        let command = AddMemberCommand {
            team: "../evil".to_string(),
            member: TEST_SENDER.to_string(),
            agent_type: "worker".to_string(),
            harness: "claude-code".to_string(),
            model: "gpt-5".to_string(),
            home_dir: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            pane_id: None,
            host: None,
            json: false,
        };

        let error = command
            .build_request(".".into(), ".".into())
            .expect_err("invalid team");

        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("sc_error::Error");
        assert_eq!(atm_error.code(), atm_error::ATM_ADDRESS_PARSE_FAILED);
    }

    #[test]
    fn build_request_rejects_invalid_member_before_core() {
        let command = AddMemberCommand {
            team: TEST_TEAM.to_string(),
            member: "../evil".to_string(),
            agent_type: "worker".to_string(),
            harness: "claude-code".to_string(),
            model: "gpt-5".to_string(),
            home_dir: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            pane_id: None,
            host: None,
            json: false,
        };

        let error = command
            .build_request(".".into(), ".".into())
            .expect_err("invalid member");

        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("sc_error::Error");
        assert_eq!(atm_error.code(), atm_error::ATM_ADDRESS_PARSE_FAILED);
    }

    #[test]
    fn set_nudge_template_build_request_rejects_invalid_kind_before_core() {
        let command = SetNudgeTemplateCommand {
            team: TEST_TEAM.to_string(),
            kind: "not-a-kind".to_string(),
            template_body: "<atm/>".to_string(),
            json: false,
        };

        let error = command
            .build_request(CallerContext {
                caller_identity: TEST_SENDER.parse().expect("caller"),
                caller_chat_id: None,
                caller_team: TEST_TEAM.parse().expect("team"),
                activity_observation: None,
            })
            .expect_err("invalid kind");

        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("sc_error::Error");
        assert_eq!(atm_error.code(), atm_error::ATM_MESSAGE_VALIDATION_FAILED);
    }

    #[test]
    fn set_nudge_template_rejects_retired_task_kind_as_unsupported() {
        for kind in [
            "task",
            "acknowledge_task",
            "delivery_task",
            "delivery_task_ack",
        ] {
            let command = SetNudgeTemplateCommand {
                team: TEST_TEAM.to_string(),
                kind: kind.to_string(),
                template_body: "<atm/>".to_string(),
                json: false,
            };

            let error = command
                .build_request(CallerContext {
                    caller_identity: TEST_SENDER.parse().expect("caller"),
                    caller_chat_id: None,
                    caller_team: TEST_TEAM.parse().expect("team"),
                    activity_observation: None,
                })
                .expect_err("retired kind");

            let atm_error = error
                .downcast_ref::<sc_error::Error>()
                .expect("sc_error::Error");
            assert_eq!(atm_error.code(), atm_error::ATM_MESSAGE_VALIDATION_FAILED);
            assert!(
                atm_error.message().contains(&format!(
                    "unsupported built-in nudge template kind `{kind}`"
                )),
                "{atm_error}"
            );
            assert_eq!(crate::exit_for_test(atm_error), 3);
        }
    }

    #[test]
    fn clear_nudge_template_accepts_retired_task_kind_for_deletion() {
        for kind in [
            "task",
            "acknowledge_task",
            "delivery_task",
            "delivery_task_ack",
        ] {
            let request = ClearNudgeTemplateCommand {
                team: TEST_TEAM.to_owned(),
                kind: kind.to_owned(),
                json: false,
            }
            .build_request(CallerContext {
                caller_team: TEST_TEAM.parse().expect("caller team"),
                caller_identity: TEST_SENDER.parse().expect("caller identity"),
                caller_chat_id: None,
                activity_observation: None,
            })
            .expect("retired kind remains clearable");
            assert_eq!(request.kind, kind);
        }
    }

    #[test]
    fn set_nudge_template_build_request_rejects_empty_template_body_before_core() {
        let command = SetNudgeTemplateCommand {
            team: TEST_TEAM.to_string(),
            kind: "delivery_ack".to_string(),
            template_body: "   ".to_string(),
            json: false,
        };

        let error = command
            .build_request(CallerContext {
                caller_identity: TEST_SENDER.parse().expect("caller"),
                caller_chat_id: None,
                caller_team: TEST_TEAM.parse().expect("team"),
                activity_observation: None,
            })
            .expect_err("empty body");

        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("sc_error::Error");
        assert_eq!(atm_error.code(), atm_error::ATM_NUDGE_TEMPLATE_BODY_EMPTY);
    }

    #[test]
    fn add_member_build_request_preserves_atm_and_member_home_dirs() {
        let command = AddMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            agent_type: "worker".to_string(),
            harness: "claude-code".to_string(),
            model: "gpt-5".to_string(),
            home_dir: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            pane_id: Some("17".to_string()),
            host: None,
            json: false,
        };

        let (_atm_home_guard, atm_home_dir) = temp_test_path("atm-home");
        let (_member_home_guard, member_home_dir) = temp_test_path("member-home");
        let request = command
            .build_request(atm_home_dir.clone(), member_home_dir.clone())
            .expect("request");

        assert_eq!(request.atm_home_dir.as_ref(), atm_home_dir.as_path());
        assert_eq!(request.member_home_dir.as_ref(), member_home_dir.as_path());
        assert!(
            matches!(request.local_backend, Some(atm_core::delivery_channel::LocalMessageReceivedBackend::Tmux { ref pane_id }) if pane_id.as_str() == "%17")
        );
    }

    #[test]
    fn add_member_build_request_validates_and_preserves_host() {
        let command = AddMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            agent_type: "worker".to_string(),
            harness: "claude-code".to_string(),
            model: "gpt-5".to_string(),
            home_dir: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            pane_id: None,
            host: Some("rand-m5.local".to_string()),
            json: false,
        };

        let (_atm_home_guard, atm_home_dir) = temp_test_path("atm-home");
        let (_member_home_guard, member_home_dir) = temp_test_path("member-home");
        let request = command
            .build_request(atm_home_dir, member_home_dir)
            .expect("request");

        assert_eq!(
            request.host.as_ref().map(|host| host.as_str()),
            Some("rand-m5.local")
        );
    }

    #[test]
    fn add_member_build_request_rejects_an_invalid_host() {
        let command = AddMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            agent_type: "worker".to_string(),
            harness: "claude-code".to_string(),
            model: "gpt-5".to_string(),
            home_dir: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            pane_id: None,
            host: Some("has a space".to_string()),
            json: false,
        };

        let (_atm_home_guard, atm_home_dir) = temp_test_path("atm-home");
        let (_member_home_guard, member_home_dir) = temp_test_path("member-home");
        command
            .build_request(atm_home_dir, member_home_dir)
            .expect_err("invalid host must be rejected before mutation");
    }

    #[test]
    #[serial(env)]
    fn add_member_defaults_member_home_dir_to_command_invocation_dir() {
        let fixture = Fixture::new();
        let command = AddMemberCommand {
            team: TEST_TEAM.to_string(),
            member: "new-member".to_string(),
            agent_type: "worker".to_string(),
            harness: "claude-code".to_string(),
            model: "gpt-5".to_string(),
            home_dir: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            pane_id: None,
            host: None,
            json: false,
        };

        fixture.with_env_and_cwd(|| {
            let member_home_dir = command.resolve_member_home_dir().expect("member home dir");
            let current_dir = home::command_invocation_dir().expect("current dir");
            assert_eq!(member_home_dir, current_dir);
        });
    }

    #[test]
    fn backup_build_request_preserves_team() {
        let command = BackupCommand {
            team: TEST_TEAM.to_string(),
            json: true,
        };

        let tempdir = TempDir::new().expect("tempdir");
        let home_dir = tempdir.path().join("home");
        let request = command.build_request(home_dir.clone()).expect("request");

        assert_eq!(request.team.as_str(), TEST_TEAM);
        assert_eq!(request.home_dir, home_dir);
    }

    #[test]
    fn update_member_build_request_preserves_target_and_caller_context() {
        let (_member_home_guard, member_home_dir) = temp_test_path("member-home");
        let command = UpdateMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            home_dir: Some(member_home_dir.clone()),
            workspace_root: None,
            harness: Some("codex-cli".to_string()),
            agent_type: Some("worker".to_string()),
            model: Some("gpt-5".to_string()),
            backend: None,
            target: None,
            session: None,
            alias: None,
            clear_alias: false,
            pane_id: Some("17".to_string()),
            host: None,
            max_tasks: None,
            json: true,
        };

        let request = command
            .build_request(CallerContext {
                caller_identity: TEST_SENDER.parse().expect("caller"),
                caller_chat_id: None,
                caller_team: TEST_TEAM.parse().expect("team"),
                activity_observation: None,
            })
            .expect("request");

        assert_eq!(request.team.as_str(), TEST_TEAM);
        assert_eq!(request.member.0.as_str(), TEST_SENDER);
        assert_eq!(request.caller_identity.as_str(), TEST_SENDER);
        assert_eq!(request.caller_team.as_str(), TEST_TEAM);
        assert_eq!(
            request.home_dir.as_ref().map(AsRef::as_ref),
            Some(member_home_dir.as_path())
        );
        assert!(
            matches!(request.local_backend, Some(atm_core::delivery_channel::LocalMessageReceivedBackend::Tmux { ref pane_id }) if pane_id.as_str() == "%17")
        );
    }

    #[test]
    fn update_member_build_request_validates_and_preserves_host() {
        let command = UpdateMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            home_dir: None,
            workspace_root: None,
            harness: None,
            agent_type: None,
            model: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            clear_alias: false,
            pane_id: None,
            host: Some("fastpc4.local".to_string()),
            max_tasks: None,
            json: false,
        };

        let request = command
            .build_request(CallerContext {
                caller_identity: TEST_SENDER.parse().expect("caller"),
                caller_chat_id: None,
                caller_team: TEST_TEAM.parse().expect("team"),
                activity_observation: None,
            })
            .expect("request");

        assert_eq!(
            request.host.as_ref().map(|host| host.as_str()),
            Some("fastpc4.local")
        );
    }

    #[test]
    fn update_member_build_request_rejects_an_invalid_host() {
        let command = UpdateMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            home_dir: None,
            workspace_root: None,
            harness: None,
            agent_type: None,
            model: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            clear_alias: false,
            pane_id: None,
            host: Some("has a space".to_string()),
            max_tasks: None,
            json: false,
        };

        command
            .build_request(CallerContext {
                caller_identity: TEST_SENDER.parse().expect("caller"),
                caller_chat_id: None,
                caller_team: TEST_TEAM.parse().expect("team"),
                activity_observation: None,
            })
            .expect_err("invalid host must be rejected before mutation");
    }

    fn update_member_max_tasks_command(max_tasks: Option<u32>) -> UpdateMemberCommand {
        UpdateMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            home_dir: None,
            workspace_root: None,
            harness: None,
            agent_type: None,
            model: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            clear_alias: false,
            pane_id: None,
            host: None,
            max_tasks,
            json: false,
        }
    }

    fn update_member_caller() -> CallerContext {
        CallerContext {
            caller_identity: TEST_SENDER.parse().expect("caller"),
            caller_chat_id: None,
            caller_team: TEST_TEAM.parse().expect("team"),
            activity_observation: None,
        }
    }

    #[test]
    fn update_member_build_request_carries_max_tasks() {
        let request = update_member_max_tasks_command(Some(3))
            .build_request(update_member_caller())
            .expect("request");
        assert_eq!(request.max_tasks.map(|max_tasks| max_tasks.get()), Some(3));

        let request = update_member_max_tasks_command(None)
            .build_request(update_member_caller())
            .expect("request");
        assert_eq!(request.max_tasks, None);
    }

    #[test]
    fn update_member_build_request_rejects_zero_max_tasks_before_mutation() {
        let error = update_member_max_tasks_command(Some(0))
            .build_request(update_member_caller())
            .expect_err("--max-tasks 0 must be rejected before mutation");
        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("an sc_error::Error validation failure");
        assert_eq!(atm_error.code(), atm_error::ATM_MESSAGE_VALIDATION_FAILED);
    }

    #[test]
    fn remove_member_build_request_preserves_target_and_caller_context() {
        let command = RemoveMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            json: true,
        };

        let request = command
            .build_request(CallerContext {
                caller_identity: TEST_SENDER.parse().expect("caller"),
                caller_chat_id: None,
                caller_team: TEST_TEAM.parse().expect("team"),
                activity_observation: None,
            })
            .expect("request");

        assert_eq!(request.team.as_str(), TEST_TEAM);
        assert_eq!(request.member.as_str(), TEST_SENDER);
        assert_eq!(request.caller_identity.as_str(), TEST_SENDER);
        assert_eq!(request.caller_team.as_str(), TEST_TEAM);
    }

    #[test]
    #[serial_test::serial(env)]
    fn remove_member_rejects_cross_team_caller() {
        let fixture = Fixture::new();
        let command = RemoveMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            json: false,
        };

        fixture.with_env_and_cwd(|| {
            let error = test_runtime()
                .block_on(command.run(CallerContext {
                    caller_identity: TEST_SENDER.parse().expect("caller"),
                    caller_chat_id: None,
                    caller_team: "other-team".parse().expect("team"),
                    activity_observation: None,
                }))
                .expect_err("cross-team caller");
            let atm_error = error
                .downcast_ref::<sc_error::Error>()
                .expect("sc_error::Error");
            assert_eq!(atm_error.code(), atm_error::ATM_MESSAGE_VALIDATION_FAILED);
            assert!(atm_error.message().contains("caller team"));
        });
    }

    #[test]
    fn restore_build_request_preserves_from_path_and_dry_run() {
        let tempdir = TempDir::new().expect("tempdir");
        let backup_path = tempdir.path().join("backup");
        let command = RestoreCommand {
            team: TEST_TEAM.to_string(),
            from: Some(backup_path.clone()),
            dry_run: true,
            json: false,
        };

        let home_dir = tempdir.path().join("home");
        let request = command.build_request(home_dir.clone()).expect("request");

        assert_eq!(request.team.as_str(), TEST_TEAM);
        assert_eq!(request.home_dir, home_dir);
        assert_eq!(request.from, Some(backup_path));
        assert!(request.dry_run);
    }

    #[test]
    #[serial_test::serial(env)]
    fn teams_run_lists_discovered_teams_without_daemon() {
        let fixture = Fixture::new();
        let command = TeamsCommand {
            command: None,
            json: true,
            members: false,
        };

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(command.run(&CliObservability::fallback()))
                .expect("teams run");
        });
    }

    /// ADR-055 decision (e)/PRD §4.2: `atm teams --json --members` runs end
    /// to end against a real (isolated, sqlite-backed) roster without a live
    /// daemon -- runtime enrichment degrades to explicit
    /// `Unknown` + `Unavailable` (and compatibility `dead`) rather than
    /// failing the whole command or asserting an offline lifecycle state.
    #[test]
    #[serial_test::serial(env)]
    fn teams_members_projection_runs_without_daemon() {
        let fixture = Fixture::new();
        let command = TeamsCommand {
            command: None,
            json: true,
            members: true,
        };

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(command.run(&CliObservability::fallback()))
                .expect("teams --members run");
        });
    }

    #[test]
    fn backup_cli_reports_skipped_entries_only_for_human_output() {
        assert_eq!(
            super::backup_skipped_warning(1, false).as_deref(),
            Some("Warning: skipped 1 unreadable directory entries during backup")
        );
        assert_eq!(super::backup_skipped_warning(0, false), None);
        assert_eq!(super::backup_skipped_warning(1, true), None);
    }

    #[test]
    #[serial_test::serial(env)]
    fn backup_and_restore_dry_run_execute_without_daemon() {
        let fixture = Fixture::new();

        fixture.with_env_and_cwd(|| {
            BackupCommand {
                team: TEST_TEAM.to_string(),
                json: true,
            }
            .run(fixture.home_dir.clone())
            .expect("backup run");
        });

        let backup_root = fixture
            .home_dir
            .join(".claude")
            .join("teams")
            .join(".backups")
            .join(TEST_TEAM);
        let backup_dir = fs::read_dir(&backup_root)
            .expect("backup root")
            .next()
            .expect("backup entry")
            .expect("backup dir")
            .path();

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(
                    RestoreCommand {
                        team: TEST_TEAM.to_string(),
                        from: Some(backup_dir),
                        dry_run: true,
                        json: true,
                    }
                    .run(fixture.home_dir.clone()),
                )
                .expect("restore run");
        });
    }

    #[test]
    #[serial(env)]
    fn add_member_run_executes_successfully_without_daemon() {
        let fixture = Fixture::new();
        let command = AddMemberCommand {
            team: TEST_TEAM.to_string(),
            member: "new-member".to_string(),
            agent_type: "worker".to_string(),
            harness: "claude-code".to_string(),
            model: "gpt-5".to_string(),
            home_dir: Some(fixture.current_dir.clone()),
            pane_id: Some("21".to_string()),
            host: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            json: true,
        };

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(command.run(fixture.home_dir.clone()))
                .expect("add-member run");
            assert!(
                fixture
                    .home_dir
                    .join(".claude/teams")
                    .join(TEST_TEAM)
                    .join("inboxes/new-member.json")
                    .exists()
            );
        });
    }

    #[test]
    #[serial(env)]
    fn update_member_run_executes_successfully_without_daemon() {
        let fixture = Fixture::new();
        let command = UpdateMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            home_dir: Some(fixture.current_dir.clone()),
            workspace_root: None,
            harness: Some("codex-cli".to_string()),
            agent_type: Some("worker".to_string()),
            model: Some("gpt-5".to_string()),
            pane_id: Some("%19".to_string()),
            host: None,
            max_tasks: None,
            backend: None,
            target: None,
            session: None,
            alias: None,
            clear_alias: false,
            json: true,
        };

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(command.run(
                    fixture.home_dir.clone(),
                    CallerContext {
                        caller_identity: TEST_SENDER.parse().expect("caller"),
                        caller_chat_id: None,
                        caller_team: TEST_TEAM.parse().expect("team"),
                        activity_observation: None,
                    },
                ))
                .expect("update-member run");
        });
    }

    #[test]
    #[serial(env)]
    fn remove_member_run_executes_successfully_without_daemon() {
        let fixture = Fixture::new();
        let command = RemoveMemberCommand {
            team: TEST_TEAM.to_string(),
            member: TEST_SENDER.to_string(),
            json: true,
        };

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(command.run(CallerContext {
                    caller_identity: TEST_SENDER.parse().expect("caller"),
                    caller_chat_id: None,
                    caller_team: TEST_TEAM.parse().expect("team"),
                    activity_observation: None,
                }))
                .expect("remove-member run");
        });
    }

    #[test]
    #[serial(env)]
    fn restore_run_executes_successfully_without_daemon() {
        let fixture = Fixture::new();

        fixture.with_env_and_cwd(|| {
            BackupCommand {
                team: TEST_TEAM.to_string(),
                json: true,
            }
            .run(fixture.home_dir.clone())
            .expect("backup run");
            let backup_root = fixture
                .home_dir
                .join(".claude/teams/.backups")
                .join(TEST_TEAM);
            let backup_dir = fs::read_dir(backup_root)
                .expect("backup root")
                .next()
                .expect("backup entry")
                .expect("backup dir")
                .path();
            test_runtime()
                .block_on(
                    RestoreCommand {
                        team: TEST_TEAM.to_string(),
                        from: Some(backup_dir),
                        dry_run: false,
                        json: true,
                    }
                    .run(fixture.home_dir.clone()),
                )
                .expect("restore run");
        });
    }

    #[test]
    #[serial(env)]
    fn set_nudge_template_executes_through_shared_override_boundary() {
        let fixture = Fixture::new();

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(
                    set_nudge_template_command(true, "<atm/>").run(&CliObservability::fallback()),
                )
                .expect("set-nudge-template run");

            let saved = atm_daemon_bootstrap::with_default_nudge_template_override_store(
                |override_store| {
                    override_store.load_template_override(
                        &TEST_TEAM.parse().expect("team"),
                        "delivery_ack".parse().expect("kind"),
                    )
                },
            )
            .expect("load override")
            .expect("saved row");
            assert_eq!(saved.template_body(), Some("<atm/>"));
            assert!(!saved.is_disabled());
        });
    }

    #[test]
    #[serial(env)]
    fn disable_nudge_template_executes_through_shared_override_boundary() {
        let fixture = Fixture::new();

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(disable_nudge_template_command(true).run(&CliObservability::fallback()))
                .expect("disable-nudge-template run");

            let saved = atm_daemon_bootstrap::with_default_nudge_template_override_store(
                |override_store| {
                    override_store.load_template_override(
                        &TEST_TEAM.parse().expect("team"),
                        "delivery_ack".parse().expect("kind"),
                    )
                },
            )
            .expect("load override")
            .expect("saved row");
            assert!(saved.is_disabled());
        });
    }

    #[test]
    #[serial(env)]
    fn clear_nudge_template_executes_through_shared_override_boundary() {
        let fixture = Fixture::new();

        fixture.with_env_and_cwd(|| {
            test_runtime()
                .block_on(
                    set_nudge_template_command(true, "<atm/>").run(&CliObservability::fallback()),
                )
                .expect("set-nudge-template run");
            test_runtime()
                .block_on(clear_nudge_template_command(true).run(&CliObservability::fallback()))
                .expect("clear-nudge-template run");

            let saved = atm_daemon_bootstrap::with_default_nudge_template_override_store(
                |override_store| {
                    override_store.load_template_override(
                        &TEST_TEAM.parse().expect("team"),
                        "delivery_ack".parse().expect("kind"),
                    )
                },
            )
            .expect("load override");
            assert!(saved.is_none());
        });
    }

    #[test]
    #[serial(env)]
    fn update_member_requires_identity_from_environment() {
        let fixture = Fixture::new();
        let (_repair_guard, repaired_home_dir) = temp_test_path("repaired-home");
        let command = update_member_command(true, repaired_home_dir);
        let _env = EnvGuard::set_many([
            ("ATM_HOME", Some(fixture.home_dir.to_str().expect("utf8"))),
            ("ATM_IDENTITY", None),
            ("ATM_TEAM", Some(TEST_TEAM)),
            ("HOME", Some(fixture.home_dir.to_str().expect("utf8"))),
        ]);
        let _cwd = CwdGuard::change_to(&fixture.current_dir);

        let error = test_runtime()
            .block_on(command.run(&CliObservability::fallback()))
            .expect_err("missing identity");

        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("sc_error::Error");
        assert_eq!(atm_error.code(), atm_error::ATM_IDENTITY_UNAVAILABLE);
    }

    #[test]
    #[serial(env)]
    fn update_member_requires_team_from_environment_not_positional_target() {
        let fixture = Fixture::new();
        let (_repair_guard, repaired_home_dir) = temp_test_path("repaired-home");
        let command = update_member_command(true, repaired_home_dir);
        let _env = EnvGuard::set_many([
            ("ATM_HOME", Some(fixture.home_dir.to_str().expect("utf8"))),
            ("ATM_IDENTITY", Some(TEST_SENDER)),
            ("ATM_TEAM", None),
            ("HOME", Some(fixture.home_dir.to_str().expect("utf8"))),
        ]);
        let _cwd = CwdGuard::change_to(&fixture.current_dir);

        let error = test_runtime()
            .block_on(command.run(&CliObservability::fallback()))
            .expect_err("missing team");

        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("sc_error::Error");
        assert_eq!(atm_error.code(), atm_error::ATM_TEAM_UNAVAILABLE);
    }

    #[test]
    #[serial(env)]
    fn update_member_rejects_invalid_identity_before_mutation() {
        let fixture = Fixture::new();
        let (_repair_guard, repaired_home_dir) = temp_test_path("repaired-home");
        let command = update_member_command(true, repaired_home_dir);
        let _env = EnvGuard::set_many([
            ("ATM_HOME", Some(fixture.home_dir.to_str().expect("utf8"))),
            ("ATM_IDENTITY", Some("../bad")),
            ("ATM_TEAM", Some(TEST_TEAM)),
            ("HOME", Some(fixture.home_dir.to_str().expect("utf8"))),
        ]);
        let _cwd = CwdGuard::change_to(&fixture.current_dir);

        let error = test_runtime()
            .block_on(command.run(&CliObservability::fallback()))
            .expect_err("invalid identity");

        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("sc_error::Error");
        assert_eq!(atm_error.code(), atm_error::ATM_IDENTITY_INVALID);
    }

    #[test]
    #[serial(env)]
    fn update_member_rejects_invalid_team_before_mutation() {
        let fixture = Fixture::new();
        let (_repair_guard, repaired_home_dir) = temp_test_path("repaired-home");
        let command = update_member_command(true, repaired_home_dir);
        let _env = EnvGuard::set_many([
            ("ATM_HOME", Some(fixture.home_dir.to_str().expect("utf8"))),
            ("ATM_IDENTITY", Some(TEST_SENDER)),
            ("ATM_TEAM", Some("../bad")),
            ("HOME", Some(fixture.home_dir.to_str().expect("utf8"))),
        ]);
        let _cwd = CwdGuard::change_to(&fixture.current_dir);

        let error = test_runtime()
            .block_on(command.run(&CliObservability::fallback()))
            .expect_err("invalid team");

        let atm_error = error
            .downcast_ref::<sc_error::Error>()
            .expect("sc_error::Error");
        assert_eq!(atm_error.code(), atm_error::ATM_TEAM_INVALID);
    }

    #[derive(clap::Parser)]
    struct AcceptanceCli {
        #[command(flatten)]
        teams: TeamsCommand,
    }

    fn parse_add(args: &[&str]) -> AddMemberCommand {
        use clap::Parser;
        let mut argv = vec!["atm", "add-member", TEST_TEAM];
        argv.extend_from_slice(args);
        match AcceptanceCli::try_parse_from(argv)
            .expect("parse add-member")
            .teams
            .command
            .expect("command")
        {
            TeamsSubcommand::AddMember(mut cmd) => {
                cmd.json = true;
                cmd
            }
            _ => panic!("expected add-member"),
        }
    }

    fn parse_update(args: &[&str]) -> UpdateMemberCommand {
        use clap::Parser;
        let mut argv = vec!["atm", "update-member", TEST_TEAM];
        argv.extend_from_slice(args);
        match AcceptanceCli::try_parse_from(argv)
            .expect("parse update-member")
            .teams
            .command
            .expect("command")
        {
            TeamsSubcommand::UpdateMember(mut cmd) => {
                cmd.json = true;
                cmd
            }
            _ => panic!("expected update-member"),
        }
    }

    fn caller() -> CallerContext {
        CallerContext {
            caller_identity: TEST_SENDER.parse().expect("caller"),
            caller_chat_id: None,
            caller_team: TEST_TEAM.parse().expect("team"),
            activity_observation: None,
        }
    }

    fn roster_members() -> Vec<atm_core::team_admin::MemberSummary> {
        super::with_retained_roster_store(|roster_store| {
            atm_core::team_admin::list_members_with_roster_store(
                roster_store,
                atm_core::team_admin::MembersQuery {
                    team: TEST_TEAM.parse().expect("team"),
                    caller_identity: None,
                    live_cwd: None,
                },
            )
        })
        .expect("list members")
        .members
    }

    fn roster_member(name: &str) -> atm_core::team_admin::MemberSummary {
        roster_members()
            .into_iter()
            .find(|member| member.name.as_str() == name)
            .unwrap_or_else(|| panic!("member {name} in roster"))
    }

    #[test]
    #[serial(env)]
    fn add_member_harness_and_role_reach_the_members_projection() {
        let fixture = Fixture::new();
        fixture.with_env_and_cwd(|| {
            let runtime = test_runtime();
            runtime
                .block_on(
                    parse_add(&["arch", "--harness", "codex-cli", "--role", "architect"])
                        .run(fixture.home_dir.clone()),
                )
                .expect("add-member with harness and role");
            let added = roster_member("arch");
            assert_eq!(added.harness, RosterHarness::CodexCli);
            assert_eq!(added.agent_type, "architect");

            runtime
                .block_on(parse_add(&["plain"]).run(fixture.home_dir.clone()))
                .expect("add-member without harness");
            assert_eq!(roster_member("plain").harness, RosterHarness::ClaudeCode);
        });
    }

    #[test]
    #[serial(env)]
    fn add_member_invalid_harness_matches_update_error_and_adds_nothing() {
        let fixture = Fixture::new();
        fixture.with_env_and_cwd(|| {
            let runtime = test_runtime();
            let before = roster_members();
            let add_error = runtime
                .block_on(
                    parse_add(&["bogus-member", "--harness", "bogus"])
                        .run(fixture.home_dir.clone()),
                )
                .expect_err("invalid harness is refused");
            let update_error = runtime
                .block_on(
                    parse_update(&[TEST_SENDER, "--harness", "bogus"])
                        .run(fixture.home_dir.clone(), caller()),
                )
                .expect_err("update-member refuses the same harness");
            assert_eq!(add_error.to_string(), update_error.to_string());
            assert_eq!(roster_members(), before, "roster unchanged");
        });
    }

    #[test]
    #[serial(env)]
    fn role_and_agent_type_store_the_same_value_on_both_commands() {
        let fixture = Fixture::new();
        fixture.with_env_and_cwd(|| {
            let runtime = test_runtime();
            for (member, flag) in [("by-role", "--role"), ("by-type", "--agent-type")] {
                runtime
                    .block_on(parse_add(&[member, flag, "dev"]).run(fixture.home_dir.clone()))
                    .expect("add-member");
                assert_eq!(roster_member(member).agent_type, "dev");
            }
            for (flag, value) in [("--role", "architect"), ("--agent-type", "qa")] {
                runtime
                    .block_on(
                        parse_update(&[TEST_SENDER, flag, value])
                            .run(fixture.home_dir.clone(), caller()),
                    )
                    .expect("update-member");
                assert_eq!(roster_member(TEST_SENDER).agent_type, value);
            }
        });
    }

    #[test]
    fn role_is_shown_in_help_for_add_and_update_member() {
        use clap::CommandFactory;
        let mut command = AcceptanceCli::command();
        for name in ["add-member", "update-member"] {
            let help = command
                .find_subcommand_mut(name)
                .unwrap_or_else(|| panic!("{name} subcommand"))
                .render_long_help()
                .to_string();
            assert!(help.contains("--role"), "{name} help lists --role:\n{help}");
        }
    }
}
