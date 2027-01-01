use super::{DoctorFinding, DoctorSeverity};
use crate::boundary::RosterEntry;
use crate::types::TeamName;
use atm_storage::contract::HarnessSessionRegistration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexBinaryProbe {
    NotProbed,
    Found,
    NotFound { searched: String },
}

pub(super) fn push_harness_session_warnings(
    team: &TeamName,
    roster: &[RosterEntry],
    findings: &mut Vec<DoctorFinding>,
) {
    for member in roster {
        if let Some(HarnessSessionRegistration::ClaudeCode {
            cross_session_inbound,
            ..
        }) = &member.harness_session
            && cross_session_inbound != "accept"
        {
            findings.push(DoctorFinding {
                severity: DoctorSeverity::Warning,
                code: atm_error::ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT,
                message: format!("Claude Code session for {}@{team} does not accept cross-session input", member.agent_name),
                remediation: Some("Set crossSessionInbound to accept in Claude Code settings and restart the session to re-register.".to_owned()),
            });
        }
    }
}

pub(super) fn push_codex_binary_warning(
    probe: &CodexBinaryProbe,
    roster: &[RosterEntry],
    findings: &mut Vec<DoctorFinding>,
) {
    if let CodexBinaryProbe::NotFound { searched } = probe
        && roster.iter().any(|member| {
            matches!(
                member.harness_session,
                Some(HarnessSessionRegistration::CodexCli { .. })
            )
        })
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
        let roster = ["accept", "deny", ""].map(|mode| {
            serde_json::from_value::<RosterEntry>(json!({
                "team_name": "example",
                "agent_name": format!("member-{}", if mode.is_empty() { "unset" } else { mode }),
                "member_kind": "permanent",
                "harness": "claude-code",
                "harness_session": {
                    "harness": "claude_code",
                    "socket_path": "/tmp/cc-socks/123.sock",
                    "cross_session_inbound": mode,
                    "registered_at": "2027-01-01T00:00:00Z",
                },
            }))
            .unwrap()
        });
        let mut findings = Vec::new();
        push_harness_session_warnings(&"example".parse().unwrap(), &roster, &mut findings);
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
            &[],
            &mut findings,
        );
        assert!(findings.is_empty());
    }

    #[test]
    fn diagnoses_a_missing_codex_binary_and_names_the_search_source() {
        let mut findings = Vec::new();
        let member = serde_json::from_value::<RosterEntry>(json!({
            "team_name": "example", "agent_name": "codex", "member_kind": "permanent",
            "harness": "codex-cli", "harness_session": {
                "harness": "codex_cli", "thread": "01234567-89ab-cdef-0123-456789abcdef",
                "registered_at": "2027-01-01T00:00:00Z"
            }
        }))
        .unwrap();
        let roster = [member];
        push_codex_binary_warning(&CodexBinaryProbe::NotProbed, &roster, &mut findings);
        push_codex_binary_warning(&CodexBinaryProbe::Found, &roster, &mut findings);
        assert!(findings.is_empty());

        let searched = "/opt/bin/codex";
        push_codex_binary_warning(
            &CodexBinaryProbe::NotFound {
                searched: searched.to_owned(),
            },
            &roster,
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
