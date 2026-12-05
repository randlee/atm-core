use std::sync::Arc;

use super::team_scope::team_message;
use super::{
    DoctorFinding, DoctorSeverity, EscalationRecipientAddress, EscalationRecipientSource,
    EscalationRecipientsDoctorReport, TeamEscalationRecipientsDoctorReport, inspect_doctor_section,
    push_doctor_error,
};
use crate::boundary::{DurableRosterStore, TaskState, TaskStore};
use crate::error_codes::AtmErrorCode;
use crate::service_runtime::LocalServiceRuntime;
use crate::types::TeamName;
use atm_storage::{DAEMON_ACTOR_NAME, EscalationScope, RosterMember, RosterSnapshot, TaskRow};

pub(super) fn task_and_roster_findings(
    runtime: &LocalServiceRuntime,
    resolved_team: Option<&TeamName>,
    findings: &mut Vec<DoctorFinding>,
) -> EscalationRecipientsDoctorReport {
    let roster_store = runtime.shared_roster_store_arc();
    let teams = doctor_teams(roster_store.as_ref(), resolved_team, findings);
    let task_store =
        inspect_doctor_section(runtime.task_store().map(Some), findings, Some("task store"));
    let daemon = daemon_recipients(task_store.as_ref(), findings);
    let teams = teams
        .into_iter()
        .filter_map(|team| team_report(roster_store.as_ref(), task_store.as_ref(), team, findings))
        .collect();
    EscalationRecipientsDoctorReport { daemon, teams }
}

fn doctor_teams(
    roster_store: &(dyn DurableRosterStore + Send + Sync),
    resolved_team: Option<&TeamName>,
    findings: &mut Vec<DoctorFinding>,
) -> Vec<TeamName> {
    let mut teams = resolved_team.map_or_else(
        || match roster_store.list_teams() {
            Ok(teams) => teams,
            Err(error) => {
                push_doctor_error(
                    findings,
                    DoctorSeverity::Error,
                    error,
                    None,
                    Some("team list"),
                );
                Vec::new()
            }
        },
        |team| vec![team.clone()],
    );
    teams.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    teams.dedup();
    teams
}

fn daemon_recipients(
    task_store: Option<&Arc<dyn TaskStore + Send + Sync>>,
    findings: &mut Vec<DoctorFinding>,
) -> Vec<EscalationRecipientAddress> {
    task_store.map_or_else(Vec::new, |store| {
        validated_recipients(inspect_doctor_section(
            store.list_escalation_recipients(&EscalationScope::Daemon),
            findings,
            Some("daemon escalation recipients"),
        ))
    })
}

fn validated_recipients(
    recipients: Vec<atm_storage::AgentAddress>,
) -> Vec<EscalationRecipientAddress> {
    recipients.into_iter().map(Into::into).collect()
}

fn team_report(
    roster_store: &(dyn DurableRosterStore + Send + Sync),
    task_store: Option<&Arc<dyn TaskStore + Send + Sync>>,
    team: TeamName,
    findings: &mut Vec<DoctorFinding>,
) -> Option<TeamEscalationRecipientsDoctorReport> {
    let roster = inspect_doctor_section(
        roster_store.load_roster(&team).map(Some),
        findings,
        Some("team roster"),
    )?;
    let tasks = task_store.map_or_else(Vec::new, |store| {
        inspect_doctor_section(
            store.list_tasks(&team, None),
            findings,
            Some("team task list"),
        )
    });
    team_findings(&team, &roster, &tasks, findings);
    let (own, effective) = team_recipients(task_store, &team, findings);
    Some(TeamEscalationRecipientsDoctorReport {
        team,
        source: if own.is_empty() {
            EscalationRecipientSource::DaemonDefault
        } else {
            EscalationRecipientSource::Team
        },
        recipients: validated_recipients(effective),
    })
}

fn team_recipients(
    task_store: Option<&Arc<dyn TaskStore + Send + Sync>>,
    team: &TeamName,
    findings: &mut Vec<DoctorFinding>,
) -> (
    Vec<atm_storage::AgentAddress>,
    Vec<atm_storage::AgentAddress>,
) {
    let Some(store) = task_store else {
        return (Vec::new(), Vec::new());
    };
    let scope = EscalationScope::Team(team.clone());
    let own = inspect_doctor_section(
        store.list_escalation_recipients(&scope),
        findings,
        Some("team escalation recipients"),
    );
    let effective = inspect_doctor_section(
        store.effective_escalation_recipients(team),
        findings,
        Some("effective escalation recipients"),
    );
    (own, effective)
}

pub(super) fn team_findings(
    team: &TeamName,
    roster: &RosterSnapshot,
    tasks: &[TaskRow],
    findings: &mut Vec<DoctorFinding>,
) {
    let lead_count = roster
        .members
        .iter()
        .filter(|member| member.agent_type == crate::schema::AgentType::Lead)
        .count();
    if lead_count == 0 {
        findings.push(DoctorFinding {
            severity: DoctorSeverity::Warning,
            code: AtmErrorCode::RosterNoLead,
            message: team_message(team, "has no lead member"),
            remediation: Some(
                "assign one lead: atm teams update-member <team> <member> --agent-type lead"
                    .to_owned(),
            ),
        });
    } else if lead_count > 1 {
        findings.push(DoctorFinding {
            severity: DoctorSeverity::Warning,
            code: AtmErrorCode::RosterMultipleLeads,
            message: team_message(team, format!("has {lead_count} lead members")),
            remediation: Some(
                "keep one lead: atm teams update-member <team> <member> --agent-type <other type>"
                    .to_owned(),
            ),
        });
    }
    reserved_name_findings(team, roster, findings);
    for task in tasks.iter().filter(|task| {
        // A task stays reported as stalled from the first full reminder
        // budget until the assignee's sustained activity resets the counters
        // (#1598); repeated lead escalations do not clear the finding.
        !matches!(task.state, TaskState::Complete(_))
            && task.reminder_count >= crate::boundary::TASK_STALLED_REMINDER_THRESHOLD
    }) {
        findings.push(DoctorFinding {
            severity: DoctorSeverity::Warning,
            code: AtmErrorCode::TaskStalled,
            message: format!(
                "task {} assigned to {} has been reminded {} times",
                task.task_id, task.assignee, task.reminder_count
            ),
            remediation: Some(
                "check the assignee or close the task: atm task close <task_id> completed --stdin"
                    .to_owned(),
            ),
        });
    }
    member_info_findings(team, roster, tasks, findings);
}

fn reserved_name_findings(
    team: &TeamName,
    roster: &RosterSnapshot,
    findings: &mut Vec<DoctorFinding>,
) {
    for member in &roster.members {
        if member.agent_name.as_str() == DAEMON_ACTOR_NAME {
            findings.push(DoctorFinding {
                severity: DoctorSeverity::Warning,
                code: AtmErrorCode::RosterReservedName,
                message: team_message(
                    team,
                    format!("contains reserved member name {DAEMON_ACTOR_NAME}"),
                ),
                remediation: Some(
                    "rename the member: atm-daemon is reserved for daemon-originated messages"
                        .to_owned(),
                ),
            });
        }
    }
}

pub(super) fn member_info_findings(
    team: &TeamName,
    roster: &RosterSnapshot,
    tasks: &[TaskRow],
    findings: &mut Vec<DoctorFinding>,
) {
    let counts = roster
        .members
        .iter()
        .map(|member| {
            let assigned = task_count(tasks, member, TaskState::Assigned);
            let active = task_count(tasks, member, TaskState::Active);
            format!(
                "{}={{assigned:{assigned}, active:{active}}}",
                member.agent_name
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    findings.push(DoctorFinding {
        severity: DoctorSeverity::Info,
        code: AtmErrorCode::ObservabilityHealthOk,
        message: team_message(team, format!("task counts: {counts}")),
        remediation: None,
    });
}

fn task_count(tasks: &[TaskRow], member: &RosterMember, state: TaskState) -> usize {
    tasks
        .iter()
        .filter(|task| task.assignee == member.agent_name && task.state == state)
        .count()
}
