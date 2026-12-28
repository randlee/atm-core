//! `atm task` command surface: the closed subcommand set `assign`, `start`,
//! `close`, `move`, `list`, `events`, plus the read-only `history` view
//! (requirements.md §15.4 rule 9, dated amendment 2026-09-26, issue #1599).
//! `history` mutates no task, event, or queue state; every other listed
//! subcommand is a state transition.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::Result;
use atm_core::address::AgentAddress;
use atm_core::doctor::DoctorQuery;
use atm_core::list::{ListQuery, TaskLedgerQuery};
use atm_core::protocol::{
    HttpApiVersion, RequestEnvelope, ResponseEnvelope, RuntimeStatusSnapshot, TaskMoveRequest,
};
use atm_core::send::NudgeMode;
use atm_core::task_close::{ClosePreflight, preflight_close, report_recipient};
use atm_core::task_query::{
    TaskEventQuery, TaskListQuery, TaskPage, select_task_events, select_task_rows,
};
use atm_core::types::{AgentName, TaskId, TeamName};
use atm_storage::{
    DAEMON_ACTOR_NAME, MoveTarget, PromptHandoff, RuntimeMemberState, TaskActor, TaskCloseOutcome,
    TaskEventRow, TaskRow,
};
use chrono::SecondsFormat;
use clap::{ArgGroup, Args, Subcommand, ValueEnum};

use crate::commands::caller_context::{
    CallerContextOverrides, CallerIdentityOverride, CallerTeamOverride, resolve_cli_caller_context,
};
use crate::commands::send::{SendCommand, TaskSendOptions, preflight_daemon_api};
use crate::composition::{
    AtmHomePath, CliComposition, InvocationDir, resolve_command_runtime_context,
};
use crate::observability::CliObservability;

#[derive(Debug, Args)]
pub struct TaskCommand {
    #[command(subcommand)]
    command: TaskSubcommand,
}

#[derive(Debug, Subcommand)]
enum TaskSubcommand {
    /// Queue view: the caller's open tasks; --all includes every member.
    List(TaskListCommand),
    /// Append-only event history of one task.
    Events(TaskEventsCommand),
    /// Assign a task with deferred notification.
    Assign(TaskAssignCommand),
    /// Start an assigned task: moves it to active and tells the assigner.
    Start(TaskStartCommand),
    /// Deliver a report and close a task with a typed outcome.
    Close(TaskCloseCommand),
    /// Reorder one member's queue.
    Move(TaskMoveCommand),
    /// Past N tasks for the team, open and completed, newest first.
    History(history::TaskHistoryCommand),
}

/// Start an assigned task: moves it to active and tells the assigner.
#[derive(Debug, Args)]
struct TaskStartCommand {
    /// ID of the assigned task to start.
    task_id: TaskId,
    /// Optional note to the assigner (what you will do first). Also accepts --stdin/--file/--template.
    #[command(flatten)]
    report: MessageSourceArgs,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    caller: CallerArgs,
}

#[derive(Debug, Args)]
struct TaskListCommand {
    /// Include every member's open tasks.
    #[arg(long)]
    all: bool,
    /// Maximum number of tasks to return.
    #[arg(long, value_name = "N", conflicts_with = "all")]
    limit: Option<usize>,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    caller: CallerArgs,
}

#[derive(Debug, Args)]
struct TaskEventsCommand {
    /// ID of the task whose events to show.
    task_id: TaskId,
    /// Maximum number of events to return.
    #[arg(long, value_name = "N", conflicts_with = "all")]
    limit: Option<usize>,
    /// Include every event instead of applying the limit.
    #[arg(long)]
    all: bool,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    caller: CallerArgs,
}

#[derive(Debug, Args)]
struct TaskAssignCommand {
    /// Member address to assign the task to.
    assignee: AgentAddress,
    /// Explicit ID for the new task.
    #[arg(long = "task-id")]
    task_id: Option<TaskId>,
    /// Place the task before this task in the assignee's queue.
    #[arg(long, value_name = "OTHER_TASK_ID", group = "placement")]
    before: Option<TaskId>,
    /// Place the task at the head of the assignee's queue.
    #[arg(long, group = "placement")]
    head: bool,
    #[command(flatten)]
    message: MessageSourceArgs,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    caller: CallerArgs,
}

impl TaskAssignCommand {
    fn placement(&self) -> Option<MoveTarget> {
        match (&self.before, self.head) {
            (Some(task_id), false) => Some(MoveTarget::Before {
                task_id: task_id.clone(),
            }),
            (None, true) => Some(MoveTarget::Head),
            (None, false) => None,
            (Some(_), true) => unreachable!("clap placement group"),
        }
    }
}

#[derive(Debug, Args)]
struct TaskCloseCommand {
    /// ID of the task to close.
    task_id: TaskId,
    /// Terminal task outcome to record.
    #[arg(value_enum)]
    outcome: OutcomeArg,
    /// Recorded on the close event; also the report body when no source is given.
    reason: Option<String>,
    #[command(flatten)]
    report: MessageSourceArgs,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    caller: CallerArgs,
}

impl TaskCloseCommand {
    fn validate(&self) -> Result<(), atm_core::error::AtmError> {
        if self.report.is_present() || self.reason.is_some() {
            Ok(())
        } else {
            Err(atm_core::error::AtmError::validation(
                "a close <id> <outcome> needs a reason or a report source",
            ))
        }
    }
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("target")
        .required(true)
        .multiple(false)
        .args(["head", "end", "before"])
))]
struct TaskMoveCommand {
    /// ID of the task to move.
    task_id: TaskId,
    /// Move the task to the head of its queue.
    #[arg(long)]
    head: bool,
    /// Move the task to the end of its queue.
    #[arg(long)]
    end: bool,
    /// Move the task before this task in its queue.
    #[arg(long, value_name = "OTHER_TASK_ID")]
    before: Option<TaskId>,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    caller: CallerArgs,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
#[value(rename_all = "lowercase")]
enum OutcomeArg {
    Completed,
    Refused,
    Cancelled,
}

impl From<OutcomeArg> for TaskCloseOutcome {
    fn from(value: OutcomeArg) -> Self {
        match value {
            OutcomeArg::Completed => Self::Completed,
            OutcomeArg::Refused => Self::Refused,
            OutcomeArg::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Debug, Args)]
struct CallerArgs {
    /// Act as this member instead of the environment identity.
    #[arg(long = "as")]
    actor: Option<String>,
    /// Override the team resolved from caller context.
    #[arg(long)]
    team: Option<String>,
}

#[derive(Debug, Args)]
struct MessageSourceArgs {
    /// Message or report body.
    #[arg(value_name = "MESSAGE", conflicts_with_all = ["file", "stdin", "template"])]
    text: Option<String>,
    /// Read the message or report body from this file.
    #[arg(long, conflicts_with_all = ["text", "stdin", "template"])]
    file: Option<PathBuf>,
    /// Read the message or report body from standard input.
    #[arg(long, conflicts_with_all = ["text", "file", "template"])]
    stdin: bool,
    /// Render the message or report body from this template file.
    #[arg(long, conflicts_with_all = ["text", "file", "stdin"])]
    template: Option<PathBuf>,
    /// JSON object providing variables for `--template`; `-` reads stdin.
    #[arg(long, requires = "template")]
    vars: Option<String>,
}

impl MessageSourceArgs {
    fn is_present(&self) -> bool {
        self.text.is_some() || self.file.is_some() || self.stdin || self.template.is_some()
    }

    fn into_send_options(
        self,
        to: String,
        caller: CallerArgs,
        task_id: Option<TaskId>,
        json: bool,
    ) -> TaskSendOptions {
        TaskSendOptions {
            to,
            message: self.text,
            team: caller.team,
            actor: caller.actor,
            file: self.file,
            stdin: self.stdin,
            template: self.template,
            vars: self.vars,
            task_id,
            json,
        }
    }
}

impl TaskCommand {
    pub async fn run(self, observability: &CliObservability) -> Result<()> {
        match self.command {
            TaskSubcommand::List(command) => command.run(observability).await,
            TaskSubcommand::Events(command) => command.run(observability).await,
            TaskSubcommand::Assign(command) => command.run(observability).await,
            TaskSubcommand::Start(command) => command.run(observability).await,
            TaskSubcommand::Close(command) => command.run(observability).await,
            TaskSubcommand::Move(command) => command.run(observability).await,
            TaskSubcommand::History(command) => command.run(observability).await,
        }
    }
}

impl TaskStartCommand {
    async fn run(self, observability: &CliObservability) -> Result<()> {
        let (home_dir, current_dir) = resolve_command_runtime_context("task start")?;
        let caller = resolve_context(&self.caller)?;
        let composition = composition("task start", observability, &home_dir, &current_dir)?;
        print!(
            "{}",
            self.execute(&composition, caller, home_dir, current_dir)
                .await?
        );
        Ok(())
    }

    async fn execute(
        self,
        composition: &CliComposition<'_>,
        caller: atm_core::caller_context::CallerContext,
        home_dir: PathBuf,
        current_dir: PathBuf,
    ) -> Result<String> {
        preflight_daemon_api(composition, HttpApiVersion::parse("1.8.0")?, "task start").await?;
        let query = task_list_request(
            home_dir.clone(),
            current_dir.clone(),
            caller.caller_identity.clone(),
            caller.caller_team.clone(),
            None,
            Some(&self.task_id),
        )?;
        let row = composition
            .list(query)
            .await?
            .task_rows
            .into_iter()
            .find(|row| row.task_id == self.task_id)
            .ok_or_else(|| {
                atm_core::error::AtmError::new(
                    atm_core::error::AtmErrorCode::TaskNotFound,
                    format!(
                        "task {} does not exist on team {}",
                        self.task_id, caller.caller_team
                    ),
                )
            })?;
        let mut report = self.report;
        if !report.is_present() {
            report.text = Some(format!("started {}", self.task_id));
        }
        let mut request = SendCommand::for_task(report.into_send_options(
            row.assigner.to_string(),
            self.caller,
            None,
            self.json,
        ))
        .build_task_start_request(home_dir, current_dir, self.task_id.clone())?;
        atm_core::send::validate_task_request(&mut request)?;
        let result = composition
            .send_hookable(request)
            .await
            .map_err(anyhow::Error::from)?;
        let result = match result {
            crate::composition::HookableOutcome::Normal(result) => result,
            crate::composition::HookableOutcome::Actions(response) => {
                return Ok(format!(
                    "{}\n",
                    crate::output::print_hook_actions(&response)
                ));
            }
        };
        if self.json {
            Ok(format!("{}\n", serde_json::to_string_pretty(&result)?))
        } else {
            Ok(format!("started {}\n", self.task_id))
        }
    }
}

impl TaskAssignCommand {
    async fn run(self, observability: &CliObservability) -> Result<()> {
        let (home_dir, current_dir) = resolve_command_runtime_context("task assign")?;
        let composition = composition("task assign", observability, &home_dir, &current_dir)?;
        print!(
            "{}",
            self.execute(&composition, home_dir, current_dir).await?
        );
        Ok(())
    }

    async fn execute(
        self,
        composition: &CliComposition<'_>,
        home_dir: PathBuf,
        current_dir: PathBuf,
    ) -> Result<String> {
        let task_id = resolve_task_id(self.task_id.clone())?;
        let placement = self.placement();
        let json = self.json;
        let assignee = self.assignee.to_string();
        let mut request = SendCommand::for_task(self.message.into_send_options(
            assignee.clone(),
            self.caller,
            Some(task_id.clone()),
            json,
        ))
        .build_request_with_mode(
            home_dir.clone(),
            current_dir.clone(),
            NudgeMode::Deferred,
            None,
        )?;
        request.placement = placement;
        preflight_daemon_api(composition, HttpApiVersion::parse("1.5.0")?, "task assign").await?;
        if let crate::composition::HookableOutcome::Actions(response) =
            composition.send_hookable(request).await?
        {
            return Ok(format!(
                "{}\n",
                crate::output::print_hook_actions(&response)
            ));
        }
        if json {
            Ok(format!("{}\n", serde_json::json!({ "task_id": task_id })))
        } else {
            Ok(format!("assigned {task_id} to {assignee}\n"))
        }
    }
}

impl TaskCloseCommand {
    async fn run(self, observability: &CliObservability) -> Result<()> {
        self.validate()?;
        let (home_dir, current_dir) = resolve_command_runtime_context("task close")?;
        let caller = resolve_context(&self.caller)?;
        let composition = composition("task close", observability, &home_dir, &current_dir)?;
        print!(
            "{}",
            self.execute(&composition, caller, home_dir, current_dir)
                .await?
        );
        Ok(())
    }

    async fn execute(
        self,
        composition: &CliComposition<'_>,
        caller: atm_core::caller_context::CallerContext,
        home_dir: PathBuf,
        current_dir: PathBuf,
    ) -> Result<String> {
        preflight_daemon_api(composition, HttpApiVersion::parse("1.5.0")?, "task close").await?;
        let query = task_list_request(
            home_dir.clone(),
            current_dir.clone(),
            caller.caller_identity.clone(),
            caller.caller_team.clone(),
            None,
            Some(&self.task_id),
        )?;
        let rows = composition.list(query).await?.task_rows;
        let row = match preflight_close(rows, &self.task_id) {
            ClosePreflight::Proceed { row } => row,
            ClosePreflight::Unknown => {
                return Err(atm_core::error::AtmError::new(
                    atm_core::error::AtmErrorCode::TaskNotFound,
                    format!(
                        "task {} does not exist on team {}",
                        self.task_id, caller.caller_team
                    ),
                )
                .into());
            }
        };
        let recipient = report_recipient(&row, &caller.caller_identity);
        let outcome: TaskCloseOutcome = self.outcome.into();
        let reason = self.reason.clone();
        let report = if self.report.is_present() {
            self.report
        } else {
            MessageSourceArgs {
                text: self.reason,
                file: None,
                stdin: false,
                template: None,
                vars: None,
            }
        };
        let mut request = SendCommand::for_task(report.into_send_options(
            recipient.to_string(),
            self.caller,
            None,
            self.json,
        ))
        .build_task_close_request(
            home_dir.clone(),
            current_dir.clone(),
            self.task_id.clone(),
            outcome,
            reason,
        )?;
        atm_core::send::validate_task_request(&mut request)?;
        let result = composition
            .send_hookable(request)
            .await
            .map_err(anyhow::Error::from)?;
        let result = match result {
            crate::composition::HookableOutcome::Normal(result) => result,
            crate::composition::HookableOutcome::Actions(response) => {
                return Ok(format!(
                    "{}\n",
                    crate::output::print_hook_actions(&response)
                ));
            }
        };
        render_task_close_result(self.json, &self.task_id, outcome, result)
    }
}

fn render_task_close_result(
    json: bool,
    task_id: &str,
    outcome: TaskCloseOutcome,
    result: atm_core::send::SendOutcome,
) -> Result<String> {
    if json {
        Ok(format!("{}\n", serde_json::to_string_pretty(&result)?))
    } else if let Some(closed) = result.already_closed {
        Ok(format!(
            "task {task_id} was already closed ({}); report delivered\n",
            closed.as_str()
        ))
    } else {
        Ok(format!("closed {task_id} ({})\n", outcome.as_str()))
    }
}

impl TaskListCommand {
    fn page(&self) -> Result<TaskPage, atm_core::error::AtmError> {
        if self.all {
            Ok(TaskPage::All)
        } else {
            self.limit
                .map_or_else(|| Ok(TaskPage::default_bounded()), TaskPage::bounded)
        }
    }

    async fn run(self, observability: &CliObservability) -> Result<()> {
        let (home_dir, current_dir) = resolve_command_runtime_context("task list")?;
        let caller = resolve_context(&self.caller)?;
        let composition = composition("task list", observability, &home_dir, &current_dir)?;
        print!(
            "{}",
            self.execute(&composition, caller, home_dir, current_dir)
                .await?
        );
        Ok(())
    }

    async fn execute(
        self,
        composition: &CliComposition<'_>,
        caller: atm_core::caller_context::CallerContext,
        home_dir: PathBuf,
        current_dir: PathBuf,
    ) -> Result<String> {
        let contract = TaskListQuery {
            team: caller.caller_team.clone(),
            assignee: (!self.all).then_some(caller.caller_identity.clone()),
            page: self.page()?,
        };
        preflight_daemon_api(composition, HttpApiVersion::parse("1.5.0")?, "task list").await?;
        let outcome = composition
            .list_hookable(task_list_request(
                home_dir.clone(),
                current_dir.clone(),
                caller.caller_identity.clone(),
                contract.team.clone(),
                contract.assignee.clone(),
                None,
            )?)
            .await?;
        let outcome = match outcome {
            crate::composition::HookableOutcome::Normal(outcome) => outcome,
            crate::composition::HookableOutcome::Actions(response) => {
                return Ok(format!(
                    "{}\n",
                    crate::output::print_hook_actions(&response)
                ));
            }
        };
        let selected = select_task_rows(outcome.task_rows, &contract);
        let runtime = if self.all {
            composition
                .doctor(DoctorQuery {
                    home_dir,
                    current_dir,
                    team_override: Some(contract.team.clone()),
                    all_teams: false,
                    caller_team: Some(contract.team),
                    caller_identity: Some(caller.caller_identity),
                    peer_http_api_version: None,
                    peer_wire_security: None,
                })
                .await?
                .runtime_status
        } else {
            None
        };
        let output =
            render_task_rows_output(&selected.rows, self.json, self.all, runtime.as_ref())?;
        print_omitted_rows(selected.omitted);
        Ok(output)
    }
}

impl TaskEventsCommand {
    fn page(&self) -> Result<TaskPage, atm_core::error::AtmError> {
        if self.all {
            Ok(TaskPage::All)
        } else {
            self.limit
                .map_or_else(|| Ok(TaskPage::default_bounded()), TaskPage::bounded)
        }
    }

    async fn run(self, observability: &CliObservability) -> Result<()> {
        let (home_dir, current_dir) = resolve_command_runtime_context("task events")?;
        let caller = resolve_context(&self.caller)?;
        let composition = composition("task events", observability, &home_dir, &current_dir)?;
        print!(
            "{}",
            self.execute(&composition, caller, home_dir, current_dir)
                .await?
        );
        Ok(())
    }

    async fn execute(
        self,
        composition: &CliComposition<'_>,
        caller: atm_core::caller_context::CallerContext,
        home_dir: PathBuf,
        current_dir: PathBuf,
    ) -> Result<String> {
        let contract = TaskEventQuery {
            team: caller.caller_team.clone(),
            task_id: self.task_id.clone(),
            assignee: None,
            page: self.page()?,
        };
        preflight_daemon_api(composition, HttpApiVersion::parse("1.5.0")?, "task events").await?;
        let ledger = TaskLedgerQuery::Events {
            task_id: contract.task_id.clone(),
            member: None,
        };
        let query = ListQuery::new(
            home_dir.clone(),
            current_dir.clone(),
            caller.caller_identity,
            None,
            contract.team.clone(),
            atm_core::types::ReadSelection::Actionable,
            false,
            None,
            None,
            None,
            None,
            None,
        )?
        .with_task_ledger(ledger.clone());
        let outcome = match composition.list_hookable(query).await? {
            crate::composition::HookableOutcome::Normal(outcome) => outcome,
            crate::composition::HookableOutcome::Actions(response) => {
                return Ok(format!(
                    "{}\n",
                    crate::output::print_hook_actions(&response)
                ));
            }
        };
        let selected = select_task_events(outcome.task_event_rows, &contract);
        let output = render_task_events(&selected.rows, &outcome.handoffs, self.json)?;
        print_omitted_rows(selected.omitted);
        Ok(output)
    }
}

fn print_omitted_rows(omitted: usize) {
    if omitted > 0 {
        eprintln!("{omitted} more rows omitted (--all)");
    }
}

impl TaskMoveCommand {
    fn target(&self) -> MoveTarget {
        match (&self.before, self.head, self.end) {
            (None, true, false) => MoveTarget::Head,
            (None, false, true) => MoveTarget::End,
            (Some(task_id), false, false) => MoveTarget::Before {
                task_id: task_id.clone(),
            },
            _ => unreachable!("clap target group"),
        }
    }

    async fn run(self, observability: &CliObservability) -> Result<()> {
        let (home_dir, current_dir) = resolve_command_runtime_context("task move")?;
        let caller = resolve_context(&self.caller)?;
        let composition = composition("task move", observability, &home_dir, &current_dir)?;
        print!("{}", self.execute(&composition, caller).await?);
        Ok(())
    }

    async fn execute(
        self,
        composition: &CliComposition<'_>,
        caller: atm_core::caller_context::CallerContext,
    ) -> Result<String> {
        let target = self.target();
        preflight_daemon_api(composition, HttpApiVersion::parse("1.6.0")?, "task move").await?;
        let response = composition
            .execute_request(RequestEnvelope::TaskMove(TaskMoveRequest {
                caller_identity: caller.caller_identity,
                caller_team: caller.caller_team,
                task_id: self.task_id,
                target,
            }))
            .await?;
        match response {
            ResponseEnvelope::HookActions(response) => Ok(format!(
                "{}\n",
                crate::output::print_hook_actions(&response)
            )),
            ResponseEnvelope::TaskMove(outcome) if self.json => {
                Ok(format!("{}\n", serde_json::to_string_pretty(&outcome)?))
            }
            ResponseEnvelope::TaskMove(outcome) => Ok(format!(
                "moved {} for {} from {} to {}",
                outcome.task_id,
                outcome.assignee,
                outcome.from.get(),
                outcome.to.get()
            ) + "\n"),
            other => Err(atm_daemon_client::unexpected_response("task move", other).into()),
        }
    }
}

fn resolve_context(
    caller: &CallerArgs,
) -> Result<atm_core::caller_context::CallerContext, atm_core::error::AtmError> {
    resolve_cli_caller_context(CallerContextOverrides {
        identity_override: caller.actor.as_deref().map(CallerIdentityOverride),
        chat_id_override: None,
        team_override: caller.team.as_deref().map(CallerTeamOverride),
    })
}

fn composition<'a>(
    command: &'static str,
    observability: &'a CliObservability,
    home_dir: &Path,
    current_dir: &Path,
) -> Result<CliComposition<'a>, atm_core::error::AtmError> {
    CliComposition::bootstrap(
        command,
        observability,
        InvocationDir::new(current_dir),
        AtmHomePath::new(home_dir),
    )
}

fn task_list_request(
    home_dir: PathBuf,
    current_dir: PathBuf,
    caller_identity: atm_core::types::AgentName,
    caller_team: TeamName,
    member: Option<atm_core::types::AgentName>,
    task_id: Option<&TaskId>,
) -> Result<ListQuery, atm_core::error::AtmError> {
    Ok(ListQuery::new(
        home_dir,
        current_dir,
        caller_identity,
        None,
        caller_team,
        atm_core::types::ReadSelection::Actionable,
        false,
        None,
        None,
        None,
        task_id.map(TaskId::as_str),
        None,
    )?
    .with_task_ledger(TaskLedgerQuery::Tasks { member }))
}

fn resolve_task_id(task_id: Option<TaskId>) -> Result<TaskId, atm_core::error::AtmError> {
    task_id.map_or_else(|| TaskId::from_str(&ulid::Ulid::generate().to_string()), Ok)
}

fn render_task_rows_output(
    rows: &[TaskRow],
    json: bool,
    grouped: bool,
    runtime: Option<&RuntimeStatusSnapshot>,
) -> Result<String> {
    if json {
        return Ok(format!("{}\n", serde_json::to_string_pretty(rows)?));
    }
    Ok(render_task_rows(rows, grouped, runtime))
}

fn render_task_rows(
    rows: &[TaskRow],
    grouped: bool,
    runtime: Option<&RuntimeStatusSnapshot>,
) -> String {
    let mut output = String::new();
    let mut current_member = None;
    for row in rows {
        if grouped && current_member.as_ref() != Some(&row.assignee) {
            if current_member.is_some() {
                writeln!(output).expect("writing to String cannot fail");
            }
            let state = runtime
                .and_then(|snapshot| {
                    snapshot
                        .members
                        .iter()
                        .find(|member| member.team == row.team && member.member == row.assignee)
                })
                .map_or("unknown", |member| runtime_state_name(member.state));
            writeln!(output, "{}", member_state_header(&row.assignee, state))
                .expect("writing to String cannot fail");
            writeln!(
                output,
                "pos  state     task_id     assigned_at               reminders assigner"
            )
            .expect("writing to String cannot fail");
            current_member = Some(row.assignee.clone());
        } else if !grouped && current_member.is_none() {
            writeln!(
                output,
                "pos  state     task_id     assigned_at               reminders assigner"
            )
            .expect("writing to String cannot fail");
            current_member = Some(row.assignee.clone());
        }
        writeln!(
            output,
            "{:<4} {:<9} {:<11} {:<25} {:<9} {}",
            row.position.map_or(0, |position| position.get()),
            row.state.as_str(),
            row.task_id.as_str(),
            row.assigned_at
                .into_inner()
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            row.reminder_count,
            row.assigner,
        )
        .expect("writing to String cannot fail");
    }
    if rows.is_empty() {
        writeln!(
            output,
            "pos  state     task_id     assigned_at               reminders assigner"
        )
        .expect("writing to String cannot fail");
    }
    output
}

const fn runtime_state_name(state: RuntimeMemberState) -> &'static str {
    match state {
        RuntimeMemberState::Unknown => "unknown",
        RuntimeMemberState::IdentityConflict => "identity_conflict",
        RuntimeMemberState::Offline => "offline",
        RuntimeMemberState::Idle => "idle",
        RuntimeMemberState::Active => "active",
        RuntimeMemberState::Blocked => "blocked",
    }
}

fn member_state_header(member: &AgentName, state: &str) -> String {
    format!("{member} (state: {state})")
}

fn render_task_events(
    rows: &[TaskEventRow],
    handoffs: &[PromptHandoff],
    json: bool,
) -> Result<String> {
    if json {
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&serde_json::json!({
                "events": rows,
                "handoffs": handoffs,
            }))?
        ));
    }
    let mut output = String::from("seq at event from→to actor detail\n");
    let mut entries = rows
        .iter()
        .enumerate()
        .map(|(rowid, row)| (row.at, 0_u8, rowid, TaskEventDisplay::Event(row)))
        .chain(
            handoffs
                .iter()
                .enumerate()
                .map(|(rowid, row)| (row.at, 1_u8, rowid, TaskEventDisplay::Prompt(row))),
        )
        .collect::<Vec<_>>();
    entries.sort_by_key(|(at, source, rowid, _)| (*at, *source, *rowid));
    for (_, _, _, entry) in entries {
        match entry {
            TaskEventDisplay::Event(row) => render_task_event_line(&mut output, row, None),
            TaskEventDisplay::Prompt(row) => render_prompt_handoff_line(&mut output, row),
        }
    }
    Ok(output)
}

enum TaskEventDisplay<'a> {
    Event(&'a TaskEventRow),
    Prompt(&'a PromptHandoff),
}

/// Renders one `task_events` ledger line, optionally prefixed with its task
/// id so `atm task history --events` can interleave rows from several tasks.
fn render_task_event_line(output: &mut String, row: &TaskEventRow, task_id: Option<&TaskId>) {
    let actor = match &row.actor {
        TaskActor::Member(member) => member.as_str(),
        TaskActor::Daemon => DAEMON_ACTOR_NAME,
    };
    let from = row.from_state.map_or("-", |state| state.as_str());
    let to = row.to_state.map_or("-", |state| state.as_str());
    let detail = row
        .detail
        .as_deref()
        .or_else(|| row.marker.map(|marker| marker.as_str()))
        .or_else(|| row.outcome.map(|outcome| outcome.as_str()))
        .unwrap_or("-");
    if let Some(task_id) = task_id {
        write!(output, "{} ", task_id.as_str()).expect("writing to String cannot fail");
    }
    writeln!(
        output,
        "{} {} {} {}→{} {} {}",
        row.seq,
        row.at
            .into_inner()
            .to_rfc3339_opts(SecondsFormat::Secs, true),
        row.event.as_str(),
        from,
        to,
        actor,
        detail,
    )
    .expect("writing to String cannot fail");
}

fn render_prompt_handoff_line(output: &mut String, row: &PromptHandoff) {
    let message_id = row
        .message_key
        .as_atm_message_id()
        .map_or_else(|_| row.message_key.as_str().to_owned(), |id| id.to_string());
    writeln!(
        output,
        "{}  prompt  {}  attempt={}  trigger={}  msg={}",
        row.at
            .into_inner()
            .to_rfc3339_opts(SecondsFormat::Secs, true),
        row.kind,
        row.attempt,
        row.trigger.as_str(),
        message_id,
    )
    .expect("writing to String cannot fail");
}

mod history;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod hook_action_tests {
    use super::*;
    use atm_core::test_support::{TEST_RECIPIENT, TEST_SENDER, TEST_TEAM};

    #[tokio::test]
    async fn task_write_keeps_hook_actions_distinct_from_send_outcomes() {
        let directory = tempfile::tempdir().unwrap();
        let observability = CliObservability::fallback();
        let (transport, recorded) = crate::commands::hook::tests::transport(
            ResponseEnvelope::HookActions(atm_core::hook::HookActionsResponse { dispatched: 3 }),
        );
        let composition = CliComposition::from_fake_transport(transport, &observability);
        let request = atm_core::send::SendRequest::new(
            directory.path().into(),
            directory.path().into(),
            TEST_SENDER.parse().unwrap(),
            &format!("{TEST_RECIPIENT}@{TEST_TEAM}"),
            TEST_TEAM.parse().unwrap(),
            atm_core::send::SendMessageSource::Inline("assigned".into()),
            None,
            false,
            Some("hooked-task".parse().unwrap()),
            false,
        )
        .unwrap();
        let result = composition.send_hookable(request).await.unwrap();
        let crate::composition::HookableOutcome::Actions(response) = result else {
            panic!("hook actions were lost")
        };
        assert_eq!(response.dispatched, 3);
        assert!(matches!(
            recorded.lock().unwrap().as_slice(),
            [RequestEnvelope::Write(_)]
        ));
    }

    #[tokio::test]
    async fn task_queries_print_hook_actions_without_normal_ledger_results() {
        let directory = tempfile::tempdir().unwrap();
        let observability = CliObservability::fallback();
        let (transport, recorded) = crate::commands::hook::tests::transport(
            ResponseEnvelope::HookActions(atm_core::hook::HookActionsResponse { dispatched: 4 }),
        );
        let composition = CliComposition::from_fake_transport(transport, &observability);
        let list = TaskListCommand {
            all: false,
            limit: None,
            json: false,
            caller: CallerArgs {
                actor: None,
                team: None,
            },
        };
        assert_eq!(
            list.execute(
                &composition,
                crate::commands::hook::tests::caller(),
                directory.path().into(),
                directory.path().into()
            )
            .await
            .unwrap(),
            "hook ran 4 actions\n"
        );
        let events = TaskEventsCommand {
            task_id: "hooked-task".parse().unwrap(),
            all: false,
            limit: None,
            json: true,
            caller: CallerArgs {
                actor: None,
                team: None,
            },
        };
        assert_eq!(
            events
                .execute(
                    &composition,
                    crate::commands::hook::tests::caller(),
                    directory.path().into(),
                    directory.path().into()
                )
                .await
                .unwrap(),
            "hook ran 4 actions\n"
        );
        assert_eq!(recorded.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn task_move_prints_hook_actions_without_a_normal_move_outcome() {
        let observability = CliObservability::fallback();
        let response =
            ResponseEnvelope::HookActions(atm_core::hook::HookActionsResponse { dispatched: 2 });
        let (transport, recorded) = crate::commands::hook::tests::transport(response);
        let composition = CliComposition::from_fake_transport(transport, &observability);
        let command = TaskMoveCommand {
            task_id: "move-task".parse().unwrap(),
            head: true,
            end: false,
            before: None,
            json: false,
            caller: CallerArgs {
                actor: None,
                team: None,
            },
        };
        assert_eq!(
            command
                .execute(&composition, crate::commands::hook::tests::caller())
                .await
                .unwrap(),
            "hook ran 2 actions\n"
        );
        assert!(matches!(
            recorded.lock().unwrap().as_slice(),
            [RequestEnvelope::TaskMove(_)]
        ));
    }
}
