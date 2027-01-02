use crate::types::{AgentName, HostName, IsoTimestamp, ModelName, PaneId, SessionId, TeamName};
use sc_error::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RosterMemberKind {
    Permanent,
    Ephemeral,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RosterHarness {
    ClaudeCode,
    CodexCli,
    GeminiCli,
    Opencode,
    Hermes,
    PythonGraft,
}

impl RosterMemberKind {
    /// Parse a stable roster member-kind spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "permanent" => Some(Self::Permanent),
            "ephemeral" => Some(Self::Ephemeral),
            _ => None,
        }
    }

    /// Return the stable member-kind spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permanent => "permanent",
            Self::Ephemeral => "ephemeral",
        }
    }
}

impl RosterHarness {
    /// Parse a stable roster harness spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claude-code" => Some(Self::ClaudeCode),
            "codex-cli" => Some(Self::CodexCli),
            "gemini-cli" => Some(Self::GeminiCli),
            "opencode" => Some(Self::Opencode),
            "hermes" => Some(Self::Hermes),
            "python-graft" => Some(Self::PythonGraft),
            _ => None,
        }
    }

    /// Return the stable CLI/JSON spelling for this roster harness.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::CodexCli => "codex-cli",
            Self::GeminiCli => "gemini-cli",
            Self::Opencode => "opencode",
            Self::Hermes => "hermes",
            Self::PythonGraft => "python-graft",
        }
    }
}

impl fmt::Display for RosterHarness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str((*self).as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentType {
    GeneralPurpose,
    Plan,
    Lead,
    Qa,
    Worker,
    Architect,
    Dev,
    Unknown(String),
}

impl Default for AgentType {
    fn default() -> Self {
        Self::Unknown(String::new())
    }
}

impl From<String> for AgentType {
    fn from(value: String) -> Self {
        match value.as_str() {
            "general-purpose" => Self::GeneralPurpose,
            "plan" => Self::Plan,
            "lead" => Self::Lead,
            "qa" => Self::Qa,
            "worker" => Self::Worker,
            "architect" => Self::Architect,
            "dev" => Self::Dev,
            _ => Self::Unknown(value),
        }
    }
}

impl AgentType {
    pub fn as_str(&self) -> &str {
        match self {
            Self::GeneralPurpose => "general-purpose",
            Self::Plan => "plan",
            Self::Lead => "lead",
            Self::Qa => "qa",
            Self::Worker => "worker",
            Self::Architect => "architect",
            Self::Dev => "dev",
            Self::Unknown(value) => value,
        }
    }
}

impl From<AgentType> for String {
    fn from(value: AgentType) -> Self {
        value.as_str().to_string()
    }
}

impl Serialize for AgentType {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl fmt::Display for AgentType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AgentType {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(Self::from(String::deserialize(deserializer)?))
    }
}

/// Validated Codex conversation UUID.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CodexThreadId(String);

impl CodexThreadId {
    pub fn parse(value: &str) -> Result<Self, Error> {
        if value.len() == 36
            && value.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
        {
            return Ok(Self(value.to_owned()));
        }
        Err(atm_error::atm_codex_thread_id_invalid())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for CodexThreadId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppSessionBinding {
    pub harness: RosterHarness,
    pub session_id: SessionId,
}

/// Hook-owned session data. Vector order preserves the original routing target.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberHarnessSessions {
    pub sessions: Vec<HarnessIdentity>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchKind {
    Herdr,
    Cli,
    App,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Running,
    Ended,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectDelivery {
    pub claude_socket: Option<std::path::PathBuf>,
    pub cross_session_inbound: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessIdentity {
    pub harness: RosterHarness,
    pub pid: Option<u32>,
    pub process_started_at: Option<u64>,
    pub process_name: Option<String>,
    pub session_id: SessionId,
    pub session_state: SessionState,
    pub launch: LaunchKind,
    pub product: Option<String>,
    pub host: Option<HostName>,
    pub observed_at: IsoTimestamp,
    pub changed_at: IsoTimestamp,
    #[serde(skip)]
    pub delivery: DirectDelivery,
}

impl HarnessIdentity {
    pub fn process_checked(&self) -> bool {
        self.launch != LaunchKind::App
    }
}

pub fn pid_confirmed(registered: Option<u32>, observed: Option<u32>) -> Option<bool> {
    registered
        .zip(observed)
        .map(|(registered, observed)| registered == observed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessProcessStatus {
    Alive,
    Gone,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HarnessReportOutcome {
    pub duplicate: bool,
    pub accepts_activity: bool,
}

impl MemberHarnessSessions {
    pub fn primary(&self) -> Option<&HarnessIdentity> {
        self.sessions
            .iter()
            .find(|session| session.session_state == SessionState::Running)
    }

    /// Applies one hook report and reports its effect on member activity.
    pub fn apply(
        &mut self,
        mut report: HarnessIdentity,
        previous_process: &mut dyn FnMut(&HarnessIdentity) -> HarnessProcessStatus,
    ) -> HarnessReportOutcome {
        let existing = self
            .sessions
            .iter()
            .position(|entry| same_harness_session(entry, &report));
        let (duplicate, accepts_activity) = if let Some(index) = existing {
            let (predecessors, slot) = self.sessions.split_at_mut(index);
            let entry = &mut slot[0];
            if report.pid.is_none() {
                report.launch = entry.launch;
                report.pid = entry.pid;
            }
            if report.observed_at < entry.observed_at
                || report.session_state == SessionState::Ended
                    && (report.session_id != entry.session_id || report.pid != entry.pid)
            {
                return HarnessReportOutcome::default();
            }
            if report.pid == entry.pid {
                report.process_started_at = report.process_started_at.or(entry.process_started_at);
                report.process_name = report.process_name.or_else(|| entry.process_name.take());
                if report.delivery == DirectDelivery::default() {
                    report.delivery = std::mem::take(&mut entry.delivery);
                }
                if report.session_id == entry.session_id
                    && report.session_state == entry.session_state
                {
                    report.changed_at = entry.changed_at;
                }
            }
            let running = report.session_state == SessionState::Running;
            *entry = report;
            let earlier_running = predecessors
                .iter()
                .filter(|other| other.session_state == SessionState::Running);
            let duplicate = running
                && earlier_running.clone().any(|other| {
                    other.process_checked()
                        && previous_process(other) == HarnessProcessStatus::Alive
                });
            let accepts_activity = if running {
                earlier_running.count() == 0
            } else {
                self.primary().is_none()
            };
            (duplicate, accepts_activity)
        } else if report.session_state == SessionState::Running {
            let mut duplicate = false;
            self.sessions.retain(|entry| {
                if entry.session_state == SessionState::Ended {
                    return false;
                }
                if !entry.process_checked() {
                    return true;
                }
                let status = previous_process(entry);
                duplicate |= status == HarnessProcessStatus::Alive;
                status != HarnessProcessStatus::Gone
            });
            let accepts_activity = self.sessions.is_empty();
            self.sessions.push(report);
            (duplicate, accepts_activity)
        } else {
            return HarnessReportOutcome::default();
        };
        HarnessReportOutcome {
            duplicate,
            accepts_activity,
        }
    }
}

fn same_harness_session(entry: &HarnessIdentity, report: &HarnessIdentity) -> bool {
    let same_id = entry.session_id == report.session_id;
    let same_process = entry.pid.is_some()
        && entry.pid == report.pid
        && entry
            .process_started_at
            .zip(report.process_started_at)
            .is_none_or(|(a, b)| a == b);
    entry.host == report.host
        && entry.harness == report.harness
        && (same_process
            || same_id && (!entry.process_checked() || entry.pid.is_none() || report.pid.is_none()))
}

pub type StoredAppSessionBindings = BTreeMap<AgentName, AppSessionBinding>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RosterMember {
    pub team_name: TeamName,
    pub agent_name: AgentName,
    pub member_kind: RosterMemberKind,
    pub harness: RosterHarness,
    #[serde(default)]
    pub agent_type: AgentType,
    #[serde(default)]
    pub model: ModelName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_pane_id: Option<PaneId>,
    #[serde(default)]
    pub metadata_json: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<AppSessionBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RosterSnapshot {
    pub team_name: TeamName,
    pub members: Vec<RosterMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshed_at: Option<IsoTimestamp>,
}

/// One durable roster identity in the database-wide Herdr namespace.
///
/// `unique_name` is the trimmed roster alias when present, otherwise the
/// canonical member name.  It deliberately remains a `String`: old databases
/// must remain readable even when a legacy alias needs remediation on the
/// next roster write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RosterUniqueName {
    pub team_name: TeamName,
    pub agent_name: AgentName,
    pub unique_name: String,
}

impl RosterUniqueName {
    #[must_use]
    pub fn from_member(member: &RosterMember) -> Self {
        let unique_name = member
            .metadata_json
            .get("alias")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|alias| !alias.is_empty())
            .unwrap_or(member.agent_name.as_str())
            .to_owned();
        Self {
            team_name: member.team_name.clone(),
            agent_name: member.agent_name.clone(),
            unique_name,
        }
    }
}

/// Returns every member in a collision group, ordered by effective name.
///
/// Keeping this scan in the shared storage contract makes preflight,
/// transactional enforcement, and doctor diagnostics agree on the exact
/// `alias ?? canonical` rule while remaining usable by non-SQLite stores.
#[must_use]
pub fn roster_unique_name_collisions(names: &[RosterUniqueName]) -> Vec<RosterUniqueName> {
    let mut sorted = names.to_vec();
    sorted.sort_by(|left, right| {
        left.unique_name
            .cmp(&right.unique_name)
            .then_with(|| left.team_name.cmp(&right.team_name))
            .then_with(|| left.agent_name.cmp(&right.agent_name))
    });

    let mut collisions = Vec::new();
    let mut start = 0;
    while start < sorted.len() {
        let end = sorted[start + 1..]
            .iter()
            .position(|entry| entry.unique_name != sorted[start].unique_name)
            .map_or(sorted.len(), |offset| start + offset + 1);
        if end - start > 1 {
            collisions.extend_from_slice(&sorted[start..end]);
        }
        start = end;
    }
    collisions
}

/// Returns proposed effective names that differ from the persisted roster.
///
/// A write is allowed to preserve legacy collisions among untouched rows. The
/// returned delta is therefore the only part of a proposed roster whose
/// collisions can reject the write.
#[must_use]
pub fn roster_write_delta(
    persisted: &[RosterUniqueName],
    proposed: &[RosterUniqueName],
) -> Vec<RosterUniqueName> {
    proposed
        .iter()
        .filter(|proposed| {
            persisted
                .iter()
                .find(|persisted| {
                    persisted.team_name == proposed.team_name
                        && persisted.agent_name == proposed.agent_name
                })
                .is_none_or(|persisted| persisted.unique_name != proposed.unique_name)
        })
        .cloned()
        .collect()
}

/// Narrows a database-wide collision set to the groups `team` participates in.
///
/// A roster write is scoped to one team, so it is answerable only for the
/// collisions its own proposed roster is part of.  Collisions between two
/// other teams are pre-existing data the write neither creates nor can
/// repair; rejecting the write for them makes every roster write in the
/// database fail once any duplicate exists anywhere, with no CLI path back
/// out.  The whole colliding group is retained so the diagnostic still names
/// the other team the caller has to avoid.
#[must_use]
pub fn team_scoped_roster_unique_name_collisions(
    collisions: &[RosterUniqueName],
    team: &TeamName,
) -> Vec<RosterUniqueName> {
    let scoped = collisions
        .iter()
        .filter(|collision| collision.team_name == *team)
        .map(|collision| collision.unique_name.as_str())
        .collect::<BTreeSet<_>>();
    collisions
        .iter()
        .filter(|collision| scoped.contains(collision.unique_name.as_str()))
        .cloned()
        .collect()
}

/// Builds the single operator-facing diagnostic for durable roster identity
/// collisions.  Both preflight and transaction enforcement use this wording
/// so a race cannot change the error contract seen by CLI or HTTP callers.
#[must_use]
pub fn roster_unique_name_collision_error(collisions: &[RosterUniqueName]) -> Error {
    let mut by_name = BTreeMap::<&str, Vec<(&TeamName, &AgentName)>>::new();
    for collision in collisions {
        by_name
            .entry(&collision.unique_name)
            .or_default()
            .push((&collision.team_name, &collision.agent_name));
    }
    let details = by_name
        .into_iter()
        .map(|(unique_name, owners)| {
            let owners = owners
                .into_iter()
                .map(|(team, member)| format!("({team}, {member})"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("`{unique_name}`: {owners}")
        })
        .collect::<Vec<_>>()
        .join("; ");
    atm_error::atm_message_validation_failed_default(format!(
        "roster unique-name collision(s): {details}; choose a distinct --alias for one conflicting member"
    ))
}

#[cfg(test)]
mod spelling_tests {
    use super::{RosterHarness, RosterMemberKind};

    #[test]
    fn roster_spellings_round_trip_and_reject_unknown_values() {
        for (value, spelling) in [
            (RosterHarness::ClaudeCode, "claude-code"),
            (RosterHarness::CodexCli, "codex-cli"),
            (RosterHarness::GeminiCli, "gemini-cli"),
            (RosterHarness::Opencode, "opencode"),
            (RosterHarness::Hermes, "hermes"),
            (RosterHarness::PythonGraft, "python-graft"),
        ] {
            assert_eq!(value.as_str(), spelling);
            assert_eq!(RosterHarness::parse(spelling), Some(value));
        }
        for (value, spelling) in [
            (RosterMemberKind::Permanent, "permanent"),
            (RosterMemberKind::Ephemeral, "ephemeral"),
        ] {
            assert_eq!(value.as_str(), spelling);
            assert_eq!(RosterMemberKind::parse(spelling), Some(value));
        }
        assert_eq!(RosterHarness::parse("unknown"), None);
        assert_eq!(RosterMemberKind::parse("unknown"), None);
    }
}

#[cfg(test)]
mod agent_type_builtin_tests {
    use super::AgentType;

    #[test]
    fn architect_and_dev_round_trip_as_builtins() {
        for (name, expected) in [("architect", AgentType::Architect), ("dev", AgentType::Dev)] {
            let parsed: AgentType = serde_json::from_str(&format!("\"{name}\"")).unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(
                serde_json::to_string(&parsed).unwrap(),
                format!("\"{name}\"")
            );
        }
    }
}

#[cfg(test)]
mod codex_thread_id_tests {
    use super::CodexThreadId;

    #[test]
    fn validates_uuid_form_on_parse_and_deserialize() {
        let valid = "01234567-89ab-CDEF-0123-456789ABCDEF";
        let parsed = CodexThreadId::parse(valid).expect("mixed hex case is allowed");
        assert_eq!(parsed.as_str(), valid);
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            serde_json::json!(valid)
        );
        assert_eq!(
            serde_json::from_value::<CodexThreadId>(serde_json::json!(valid)).unwrap(),
            parsed
        );
        for invalid in [
            "",
            "0123456789abcdef0123456789ABCDEF",
            "01234567-89ab-CDEF-0123-456789ABCDEG",
            "01234567_89ab-CDEF-0123-456789ABCDEF",
        ] {
            assert!(CodexThreadId::parse(invalid).is_err());
            assert!(serde_json::from_value::<CodexThreadId>(serde_json::json!(invalid)).is_err());
        }
    }
}

#[cfg(test)]
mod harness_identity_tests {
    use super::*;

    fn report(pid: u32, session: &str, state: SessionState, at: &str) -> HarnessIdentity {
        let observed_at = at.parse().unwrap();
        HarnessIdentity {
            harness: RosterHarness::CodexCli,
            pid: Some(pid),
            process_started_at: Some(u64::from(pid)),
            process_name: Some("codex".to_owned()),
            session_id: SessionId::new(session).unwrap(),
            session_state: state,
            launch: LaunchKind::Cli,
            product: None,
            host: None,
            observed_at,
            changed_at: observed_at,
            delivery: DirectDelivery::default(),
        }
    }

    #[test]
    fn duplicate_keeps_original_and_clear_end_resume_follow_the_hook() {
        let t0 = "2026-12-01T00:00:00Z";
        let t1 = "2026-12-01T00:00:01Z";
        let t2 = "2026-12-01T00:00:02Z";
        let mut state = MemberHarnessSessions::default();
        let mut alive = |_: &HarnessIdentity| HarnessProcessStatus::Alive;
        let mut gone = |_: &HarnessIdentity| HarnessProcessStatus::Gone;
        assert!(
            !state
                .apply(report(41, "initial", SessionState::Running, t0), &mut alive)
                .duplicate
        );
        assert!(
            state
                .apply(report(42, "fork", SessionState::Running, t1), &mut alive)
                .duplicate
        );
        assert!(
            state
                .apply(report(42, "fork", SessionState::Running, t2), &mut alive)
                .duplicate
        );
        assert_eq!(state.primary().unwrap().pid, Some(41));
        assert!(
            !state
                .apply(report(41, "cleared", SessionState::Running, t2), &mut alive)
                .duplicate
        );
        assert_eq!(state.sessions.len(), 2);
        assert_eq!(state.primary().unwrap().session_id.as_ref(), "cleared");
        assert!(
            !state
                .apply(report(41, "initial", SessionState::Ended, t2), &mut alive)
                .duplicate
        );
        assert_eq!(state.primary().unwrap().pid, Some(41));
        assert!(
            !state
                .apply(report(41, "cleared", SessionState::Ended, t2), &mut alive)
                .duplicate
        );
        assert_eq!(state.primary().unwrap().pid, Some(42));
        assert!(
            !state
                .apply(report(43, "cleared", SessionState::Running, t2), &mut gone)
                .duplicate
        );
        assert_eq!(state.sessions.len(), 1);
        assert_eq!(state.primary().unwrap().pid, Some(43));
    }

    #[test]
    fn report_outcome_distinguishes_primary_duplicate_and_stale_updates() {
        let t0 = "2026-12-01T00:00:00Z";
        let t1 = "2026-12-01T00:00:01Z";
        let mut sessions = MemberHarnessSessions::default();
        let mut alive = |_: &HarnessIdentity| HarnessProcessStatus::Alive;
        let now = sessions.apply(report(41, "owner", SessionState::Running, t1), &mut alive);
        assert!(now.accepts_activity);
        let stale = sessions.apply(report(41, "owner", SessionState::Running, t0), &mut alive);
        assert!(!stale.accepts_activity);
        let duplicate = sessions.apply(report(42, "other", SessionState::Running, t1), &mut alive);
        assert!(duplicate.duplicate);
        assert!(!duplicate.accepts_activity);
    }

    #[test]
    fn pidless_report_from_a_detached_hook_preserves_cli_identity() {
        let mut sessions = MemberHarnessSessions::default();
        let mut unexpected_probe = |_: &HarnessIdentity| panic!("matching report needs no probe");
        let initial = report(41, "owner", SessionState::Running, "2026-12-01T00:00:00Z");
        sessions.apply(initial, &mut unexpected_probe);

        let mut detached = report(41, "owner", SessionState::Running, "2026-12-01T00:00:01Z");
        detached.launch = LaunchKind::App;
        detached.pid = None;
        let observed_at = detached.observed_at;
        assert!(
            sessions
                .apply(detached, &mut unexpected_probe)
                .accepts_activity
        );

        assert_eq!(sessions.sessions.len(), 1);
        let entry = sessions.primary().unwrap();
        assert_eq!(entry.pid, Some(41));
        assert_eq!(entry.launch, LaunchKind::Cli);
        assert_eq!(entry.observed_at, observed_at);
    }

    #[test]
    fn app_resume_does_not_probe_pid_and_failed_probe_keeps_original() {
        let t0 = "2026-12-01T00:00:00Z";
        let t1 = "2026-12-01T00:00:01Z";
        let mut state = MemberHarnessSessions::default();
        let mut first = report(41, "desktop", SessionState::Running, t0);
        first.launch = LaunchKind::App;
        let mut resumed = report(42, "desktop", SessionState::Running, t1);
        resumed.launch = LaunchKind::App;
        let mut forbidden_probe = |_: &HarnessIdentity| panic!("app PID must not be probed");
        assert!(!state.apply(first, &mut forbidden_probe).duplicate);
        assert!(!state.apply(resumed, &mut forbidden_probe).duplicate);
        assert_eq!(state.sessions.len(), 1);
        assert_eq!(state.primary().unwrap().pid, Some(42));

        let mut state = MemberHarnessSessions::default();
        let mut unknown = |_: &HarnessIdentity| HarnessProcessStatus::Unknown;
        assert!(
            !state
                .apply(report(41, "old", SessionState::Running, t0), &mut unknown)
                .duplicate
        );
        assert!(
            !state
                .apply(report(42, "new", SessionState::Running, t1), &mut unknown)
                .duplicate
        );
        assert_eq!(state.primary().unwrap().pid, Some(41));
    }
}
