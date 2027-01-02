//! Registration, ownership and observations for local harness sessions.

use super::LocalServiceRuntime;
use crate::types::{AgentName, TeamName};
use sc_error::Error;

impl LocalServiceRuntime {
    pub fn session_owner(
        &self,
        session_id: &crate::types::SessionId,
        allow_unconfirmed_app: bool,
    ) -> Result<crate::protocol::SessionResolveResponse, Error> {
        let mut found: Option<crate::protocol::SessionResolveResponse> = None;
        for team in self.roster_runtime.list_teams() {
            for row in self.roster_runtime.load_team_roster(&team) {
                let binding_matches = allow_unconfirmed_app
                    && row
                        .harness_session
                        .is_some_and(|binding| &binding.session_id == session_id);
                let live_matches = self
                    .roster_ephemeral_state(&team, &row.agent_name)
                    .is_some_and(|state| {
                        state.runtime.harness_sessions.sessions.iter().any(|entry| {
                            &entry.session_id == session_id
                                && entry.session_state == crate::protocol::SessionState::Running
                                && (entry.launch == crate::protocol::LaunchKind::App
                                    || self.process_probe.harness_process_status(entry)
                                        != atm_storage::contract::HarnessProcessStatus::Gone)
                        })
                    });
                if binding_matches || live_matches {
                    if let Some(previous) = found {
                        return Err(atm_error::atm_identity_conflict(format!(
                            "session is registered to {}@{} and {}@{}",
                            previous.member, previous.team, row.agent_name, team
                        )));
                    }
                    found = Some(crate::protocol::SessionResolveResponse {
                        team: team.clone(),
                        member: row.agent_name,
                    });
                }
            }
        }
        found.ok_or_else(atm_error::atm_identity_unavailable)
    }

    pub fn verify_session_owner(
        &self,
        session_id: &crate::types::SessionId,
        team: &TeamName,
        member: &AgentName,
    ) -> Result<(), Error> {
        match self.session_owner(session_id, true) {
            Ok(owner) if &owner.team != team || &owner.member != member => {
                Err(atm_error::atm_identity_conflict(format!(
                    "{member}@{team} supplied a session registered to {}@{}",
                    owner.member, owner.team
                )))
            }
            Err(error) if !error.is(atm_error::ATM_IDENTITY_UNAVAILABLE) => Err(error),
            _ => Ok(()),
        }
    }

    pub fn register_harness_session(
        &self,
        team: &TeamName,
        member: &AgentName,
        report: atm_storage::contract::HarnessIdentity,
    ) -> Result<(bool, bool), Error> {
        let mut writer = self
            .session_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.verify_session_owner(&report.session_id, team, member)?;
        if report.launch == crate::protocol::LaunchKind::App {
            let binding = atm_storage::contract::AppSessionBinding {
                harness: report.harness,
                session_id: report.session_id.clone(),
            };
            if !self
                .roster_store
                .set_app_session_binding(team, member, binding)?
            {
                return Ok((false, false));
            }
        }
        let session_id = report.session_id.clone();
        let result = self
            .report_harness_session(team, member, report)
            .map(|outcome| outcome.duplicate);
        if result.is_some() {
            writer.remove(&session_id);
        }
        Ok((result == Some(false), result == Some(true)))
    }

    pub fn observe_caller_pid(
        &self,
        team: &TeamName,
        member: &AgentName,
        pid: Option<u32>,
        observed_at: crate::types::IsoTimestamp,
    ) {
        self.roster_runtime.observe_caller_pid(
            team,
            member,
            atm_storage::contract::CallerPidObservation {
                pid: pid.filter(|pid| *pid != 0),
                observed_at,
            },
        );
    }

    /// Records one authenticated hook observation in the canonical runtime mirror.
    pub fn report_harness_session(
        &self,
        team: &TeamName,
        member: &AgentName,
        mut report: atm_storage::contract::HarnessIdentity,
    ) -> Option<atm_storage::contract::HarnessReportOutcome> {
        if let Some(process) = report
            .pid
            .and_then(|pid| self.process_probe.process_identity(pid))
        {
            report.process_started_at = Some(process.started_at);
            report.process_name = Some(process.name);
        }
        self.roster_runtime
            .report_harness_session(team, member, report, &mut |entry| {
                self.process_probe.harness_process_status(entry)
            })
    }
}
