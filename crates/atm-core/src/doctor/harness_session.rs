use super::{DoctorFinding, DoctorSeverity};
use crate::types::{AgentName, TeamName};
use atm_storage::contract::{RosterHarness, RosterRuntimeObservation, SessionState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexBinaryProbe {
    NotProbed,
    Found,
    NotFound { searched: String },
}

pub(super) fn push_harness_session_warnings(
    team: &TeamName,
    observations: &[(AgentName, RosterRuntimeObservation)],
    probe: &dyn crate::process::ProcessProbe,
    findings: &mut Vec<DoctorFinding>,
) {
    for (member, observation) in observations {
        let running = observation
            .harness_sessions
            .sessions
            .iter()
            .filter(|entry| entry.session_state == SessionState::Running)
            .collect::<Vec<_>>();
        if crate::protocol::has_duplicate_harness_identity(
            &observation.harness_sessions.sessions,
            |entry| probe.harness_process_status(entry),
        ) {
            findings.push(DoctorFinding {
                severity: DoctorSeverity::Warning,
                code: atm_error::ATM_IDENTITY_CONFLICT,
                message: format!(
                    "DUPLICATE {member}@{team}: harness PIDs {:?}",
                    running.iter().map(|entry| entry.pid).collect::<Vec<_>>()
                ),
                remediation: Some(
                    "Notify the team lead and resolve the duplicate identity before starting work."
                        .to_owned(),
                ),
            });
        }
        if running.iter().any(|entry| {
            entry.harness == RosterHarness::ClaudeCode
                && entry.delivery.cross_session_inbound.as_deref() != Some("accept")
        }) {
            findings.push(DoctorFinding {
                severity: DoctorSeverity::Warning,
                code: atm_error::ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT,
                message: format!("Claude Code session for {member}@{team} does not accept cross-session input"),
                remediation: Some("Set crossSessionInbound to accept in Claude Code settings and restart the session to re-register.".to_owned()),
            });
        }
    }
}

pub(super) fn has_registered_codex(
    runtime: &crate::LocalServiceRuntime,
    teams: &[crate::types::TeamName],
) -> bool {
    teams
        .iter()
        .flat_map(|team| runtime.roster_runtime_observations(team))
        .any(|(_, observation)| {
            observation
                .harness_sessions
                .primary()
                .is_some_and(|entry| entry.harness == RosterHarness::CodexCli)
        })
}

pub(super) fn push_codex_binary_warning(
    probe: &CodexBinaryProbe,
    has_registered_codex: bool,
    findings: &mut Vec<DoctorFinding>,
) {
    if let CodexBinaryProbe::NotFound { searched } = probe
        && has_registered_codex
    {
        findings.push(DoctorFinding {
            severity: DoctorSeverity::Warning,
            code: atm_error::ATM_WARNING_CODEX_BINARY_NOT_FOUND,
            message: format!("Codex binary not found in {searched}"),
            remediation: Some(format!(
                "Make Codex available in {searched} or set codex.binary_path in .atm.toml."
            )),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diagnoses_only_claude_sessions_that_do_not_accept_input() {
        use atm_storage::contract::{HarnessIdentity, MemberHarnessSessions};
        let roster = ["accept", "deny", ""].map(|mode| {
            let mut entry: HarnessIdentity = serde_json::from_value(json!({
                "harness": "claude-code", "pid": 123, "session_id": "claude-session",
                "session_state": "running", "launch": "cli",
                "observed_at": "2027-01-01T00:00:00Z", "changed_at": "2027-01-01T00:00:00Z",
            }))
            .unwrap();
            entry.delivery.cross_session_inbound = Some(mode.to_owned());
            let name = format!("member-{}", if mode.is_empty() { "unset" } else { mode })
                .parse()
                .unwrap();
            (
                name,
                RosterRuntimeObservation {
                    harness_sessions: MemberHarnessSessions {
                        sessions: vec![entry],
                    },
                    ..Default::default()
                },
            )
        });
        let mut findings = Vec::new();
        push_harness_session_warnings(
            &"example".parse().unwrap(),
            &roster,
            &crate::process::OsProcessProbe,
            &mut findings,
        );
        assert_eq!(findings.len(), 2);
        for (finding, member) in findings.iter().zip(["member-deny", "member-unset"]) {
            assert_eq!(
                finding.code,
                atm_error::ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT
            );
            assert!(finding.message.contains(member));
            let remediation = finding.remediation.as_deref().unwrap();
            assert!(remediation.contains("crossSessionInbound"));
            assert!(remediation.contains("restart the session"));
        }
    }

    #[test]
    fn missing_codex_binary_without_codex_registration_is_not_a_warning() {
        let mut findings = Vec::new();
        push_codex_binary_warning(
            &CodexBinaryProbe::NotFound {
                searched: "PATH".to_owned(),
            },
            false,
            &mut findings,
        );
        assert!(findings.is_empty());
    }

    #[test]
    fn diagnoses_a_missing_codex_binary_and_names_the_search_source() {
        let mut findings = Vec::new();
        push_codex_binary_warning(&CodexBinaryProbe::NotProbed, true, &mut findings);
        push_codex_binary_warning(&CodexBinaryProbe::Found, true, &mut findings);
        assert!(findings.is_empty());

        let searched = "/opt/bin/codex";
        push_codex_binary_warning(
            &CodexBinaryProbe::NotFound {
                searched: searched.to_owned(),
            },
            true,
            &mut findings,
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(
            findings[0].code,
            atm_error::ATM_WARNING_CODEX_BINARY_NOT_FOUND
        );
        assert!(
            findings[0]
                .remediation
                .as_deref()
                .unwrap()
                .contains(searched)
        );
    }
}
