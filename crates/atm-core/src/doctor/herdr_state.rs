use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::delivery_channel::HerdrSession;
use sc_error::Error;

use crate::types::AgentName;

use super::DoctorFinding;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HerdrTransportKind {
    #[default]
    Cli,
    Socket,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HerdrEndpointProvenance {
    Session,
    SocketPath,
    HerdrDefault,
}

/// A sanitized endpoint suitable for doctor output. Raw filesystem paths do
/// not cross the Herdr boundary into core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HerdrEndpointDisplay(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HerdrEndpointDisplayRoot {
    XdgConfigHome,
    Home,
    AppData,
    Configured,
}

impl HerdrEndpointDisplay {
    /// Converts a transport-owned endpoint into a symbolic display path.
    ///
    /// Only normal, relative components cross into the core DTO. This keeps
    /// the user's actual home, config, and socket roots out of doctor output.
    pub fn from_relative(
        root: HerdrEndpointDisplayRoot,
        relative: &Path,
        named_pipe: bool,
    ) -> Result<Self, Error> {
        let components = relative
            .components()
            .map(|component| match component {
                Component::Normal(component) => {
                    component.to_str().map(str::to_owned).ok_or_else(|| {
                        atm_error::from_code_with_defaults(
                            atm_error::ATM_CONFIG_PARSE_FAILED,
                            "Herdr endpoint contains a non-Unicode component",
                        )
                    })
                }
                _ => Err(atm_error::from_code_with_defaults(
                    atm_error::ATM_CONFIG_PARSE_FAILED,
                    "Herdr endpoint must contain only relative normal components",
                )),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if components.is_empty() {
            return Err(atm_error::from_code_with_defaults(
                atm_error::ATM_CONFIG_PARSE_FAILED,
                "Herdr endpoint must not be empty",
            ));
        }

        let path = components.join("/");
        let value = match root {
            HerdrEndpointDisplayRoot::XdgConfigHome => format!("$XDG_CONFIG_HOME/{path}"),
            HerdrEndpointDisplayRoot::Home => format!("$HOME/{path}"),
            HerdrEndpointDisplayRoot::AppData => format!("%APPDATA%/{path}"),
            HerdrEndpointDisplayRoot::Configured => {
                format!(
                    "<configured>/{}",
                    components.last().expect("nonempty components")
                )
            }
        };
        let value = if named_pipe {
            format!(r"\\.\pipe\{value}")
        } else {
            value
        };
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for HerdrEndpointDisplay {
    type Error = atm_error::Rendered;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let display = value.strip_prefix(r"\\.\pipe\").unwrap_or(&value);
        let (prefix, relative) = display
            .split_once('/')
            .ok_or_else(|| invalid_endpoint_display(&value))?;
        if !matches!(
            prefix,
            "$XDG_CONFIG_HOME" | "$HOME" | "%APPDATA%" | "<configured>"
        ) || relative.is_empty()
            || relative.split('/').any(|component| {
                component.is_empty()
                    || component == "."
                    || component == ".."
                    || component.contains('\\')
            })
        {
            return Err(invalid_endpoint_display(&value).into());
        }
        Ok(Self(value))
    }
}

impl From<HerdrEndpointDisplay> for String {
    fn from(value: HerdrEndpointDisplay) -> Self {
        value.0
    }
}

fn invalid_endpoint_display(value: &str) -> Error {
    atm_error::from_code_with_defaults(
        atm_error::ATM_CONFIG_PARSE_FAILED,
        format!("Herdr endpoint display is not a supported symbolic path: {value}"),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HerdrBinaryProvenance {
    Configured,
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HerdrBinaryResolution {
    pub path: PathBuf,
    pub provenance: HerdrBinaryProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HerdrPresenceOutcome {
    Visible,
    Finding {
        finding: DoctorFinding,
    },
    Infrastructure {
        #[serde(with = "atm_error::code_serde")]
        code: sc_error::Code,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HerdrVersion {
    display: String,
    parsed: semver::Version,
}

impl HerdrVersion {
    pub fn parse(value: impl Into<String>) -> Result<Self, Error> {
        let value = value.into();
        let version = semver::Version::parse(&value).map_err(|_| {
            atm_error::from_code_with_defaults(
                atm_error::ATM_HERDR_UNAVAILABLE,
                "Herdr returned an invalid semantic version",
            )
        })?;
        Ok(Self {
            display: version.to_string(),
            parsed: version,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.display
    }

    #[must_use]
    pub const fn as_semver(&self) -> &semver::Version {
        &self.parsed
    }
}

impl TryFrom<String> for HerdrVersion {
    type Error = atm_error::Rendered;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value).map_err(Into::into)
    }
}

impl From<HerdrVersion> for String {
    fn from(value: HerdrVersion) -> Self {
        value.display
    }
}

impl fmt::Display for HerdrVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.display)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrRosterMember {
    pub ordinal: usize,
    pub name: AgentName,
    pub herdr_agent: crate::HerdrAgentName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HerdrMemberPresence {
    #[serde(skip)]
    pub ordinal: usize,
    pub name: AgentName,
    /// Effective Herdr identity used for this probe. This differs from the
    /// canonical roster name when the member has a durable roster alias. A
    /// v1.1.0 peer omits this additive v1.2.0 field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_agent: Option<crate::HerdrAgentName>,
    /// Optional diagnostics; missing or malformed values are unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreground_pids: Vec<u32>,
    pub outcome: HerdrPresenceOutcome,
}

impl HerdrMemberPresence {
    /// Compare observations without changing runtime identity, liveness or delivery.
    #[must_use]
    pub fn disagreements(
        &self,
        hook_state: crate::protocol::RuntimeMemberState,
        herdr_status: Option<atm_storage::contract::HerdrStatusObservation>,
        sessions: &[crate::protocol::HarnessIdentity],
    ) -> Vec<String> {
        use crate::protocol::{LaunchKind, RuntimeMemberState, SessionState};
        if !matches!(self.outcome, HerdrPresenceOutcome::Visible) {
            return Vec::new();
        }
        let Some(session) = sessions.iter().find(|entry| {
            entry.launch == LaunchKind::Herdr && entry.session_state == SessionState::Running
        }) else {
            return Vec::new();
        };
        let mut differences = Vec::new();
        if let Some(herdr) = herdr_status
            && hook_state != RuntimeMemberState::Unknown
            && herdr.status != RuntimeMemberState::Unknown
            && herdr.status != hook_state
        {
            differences.push(format!(
                "status: atm={} herdr={}",
                serde_json::to_value(hook_state)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned()),
                serde_json::to_value(herdr.status)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned())
            ));
        }
        if let Some(herdr) = &self.agent_session
            && session.session_id.as_ref() != herdr
        {
            differences.push(format!("session: atm={} herdr={herdr}", session.session_id));
        }
        if let Some(pid) = session.pid
            && !self.foreground_pids.is_empty()
            && !self.foreground_pids.contains(&pid)
        {
            differences.push(format!("pid: atm={pid} herdr={:?}", self.foreground_pids));
        }
        differences
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HerdrDoctorState {
    Ok {
        version: HerdrVersion,
        protocol: u32,
    },
    NotConfigured,
    BinaryNotFound {
        searched: Vec<PathBuf>,
    },
    BinaryNotExecutable {
        path: PathBuf,
        cause: String,
    },
    BelowMinimum {
        version: HerdrVersion,
        minimum: HerdrVersion,
    },
    ServerNotRunning {
        endpoint_named_by_herdr: Option<HerdrEndpointDisplay>,
    },
    ClientServerMismatch {
        client: Option<HerdrVersion>,
        server: Option<HerdrVersion>,
    },
    EndpointUnreachable {
        endpoint: HerdrEndpointDisplay,
    },
    PermissionDenied {
        endpoint: HerdrEndpointDisplay,
    },
    ProbeTimedOut {
        #[serde(with = "duration_millis")]
        after: Duration,
    },
    UnexpectedResponse {
        code: Option<String>,
        detail: String,
    },
    Other {
        #[serde(with = "atm_error::code_serde")]
        code: sc_error::Code,
        detail: String,
    },
}

impl HerdrDoctorState {
    #[must_use]
    pub const fn remedy(&self) -> &'static str {
        match self {
            Self::Ok { .. } => "none",
            Self::NotConfigured => "Configure Herdr only if desired",
            Self::BinaryNotFound { .. } => "Install Herdr or correct binary_path",
            Self::BinaryNotExecutable { .. } => "Correct permissions or path",
            Self::BelowMinimum { .. } => "Upgrade Herdr",
            Self::ServerNotRunning { .. } => "Start the endpoint as the same user",
            Self::ClientServerMismatch { .. } => "Use Herdr handoff coordination",
            Self::EndpointUnreachable { .. } => "Start Herdr or correct endpoint config",
            Self::PermissionDenied { .. } => "Align per-user ownership or permissions",
            Self::ProbeTimedOut { .. } => "Inspect Herdr health and retry",
            Self::UnexpectedResponse { .. } => "Verify supported Herdr and capture response",
            Self::Other { .. } => "Follow detail and file a compatibility finding",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HerdrEndpointObservation {
    pub session: Option<HerdrSession>,
    pub provenance: HerdrEndpointProvenance,
    #[serde(default)]
    pub transport: HerdrTransportKind,
    pub endpoint: Option<HerdrEndpointDisplay>,
    pub binary: Option<HerdrBinaryResolution>,
    pub state: HerdrDoctorState,
    pub live_handoff: Option<bool>,
    pub members: Vec<HerdrMemberPresence>,
    /// Endpoint-wide findings, such as a named Herdr session selected by
    /// roster rows but unavailable at doctor time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<super::DoctorFinding>,
}

mod duration_millis {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;
    pub fn serialize<S: Serializer>(value: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u128(value.as_millis())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        Ok(Duration::from_millis(u64::deserialize(deserializer)?))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn comparisons_show_only_known_disagreements_without_changing_sessions() {
        use super::{HerdrMemberPresence, HerdrPresenceOutcome};
        use crate::protocol::{HarnessIdentity, RuntimeMemberState};
        let identity: HarnessIdentity = serde_json::from_value(serde_json::json!({
            "harness":"codex-cli", "pid":42, "session_id":"session-a", "session_state":"running", "launch":"herdr",
            "observed_at":"2027-01-01T00:00:00Z", "changed_at":"2027-01-01T00:00:00Z"
        })).unwrap();
        let original = identity.clone();
        let mut presence = HerdrMemberPresence {
            ordinal: 0,
            name: "member".parse().unwrap(),
            herdr_agent: None,
            agent_session: Some("session-a".into()),
            foreground_pids: vec![42],
            outcome: HerdrPresenceOutcome::Visible,
        };
        assert!(
            presence
                .disagreements(
                    RuntimeMemberState::Active,
                    None,
                    std::slice::from_ref(&identity)
                )
                .is_empty()
        );
        let at = "2027-01-01T00:00:00Z".parse().unwrap();
        let blocked = Some(atm_storage::contract::HerdrStatusObservation {
            status: RuntimeMemberState::Blocked,
            observed_at: at,
            changed_at: at,
            absent_since: None,
        });
        presence.agent_session = Some("session-b".into());
        presence.foreground_pids = vec![99];
        let differences = presence.disagreements(
            RuntimeMemberState::Active,
            blocked,
            std::slice::from_ref(&identity),
        );
        assert_eq!(differences.len(), 3);
        assert!(differences[0].contains("status: atm=active herdr=blocked"));
        assert!(differences[1].contains("session: atm=session-a herdr=session-b"));
        assert!(differences[2].contains("pid: atm=42 herdr=[99]"));
        presence.agent_session = None;
        presence.foreground_pids.clear();
        assert!(
            presence
                .disagreements(
                    RuntimeMemberState::Active,
                    None,
                    std::slice::from_ref(&identity)
                )
                .is_empty()
        );
        assert!(
            presence
                .disagreements(RuntimeMemberState::Active, None, &[])
                .is_empty()
        );
        assert_eq!(identity, original);
        let mut cli = identity.clone();
        cli.launch = crate::protocol::LaunchKind::Cli;
        assert!(
            presence
                .disagreements(RuntimeMemberState::Active, blocked, &[cli])
                .is_empty()
        );
    }
    use std::path::Path;

    use super::{HerdrEndpointDisplay, HerdrEndpointDisplayRoot, HerdrVersion};

    #[test]
    fn endpoint_display_redacts_roots_and_keeps_only_normal_components() {
        let home = HerdrEndpointDisplay::from_relative(
            HerdrEndpointDisplayRoot::Home,
            Path::new(".config/herdr/socket"),
            false,
        )
        .expect("relative path");
        let configured = HerdrEndpointDisplay::from_relative(
            HerdrEndpointDisplayRoot::Configured,
            Path::new("private/nested/socket"),
            false,
        )
        .expect("relative path");

        assert_eq!(home.as_str(), "$HOME/.config/herdr/socket");
        assert_eq!(configured.as_str(), "<configured>/socket");
        for invalid in [
            Path::new("/private/socket"),
            Path::new("../socket"),
            Path::new("."),
        ] {
            assert_eq!(
                HerdrEndpointDisplay::from_relative(HerdrEndpointDisplayRoot::Home, invalid, false)
                    .expect_err("non-normal path must fail")
                    .code(),
                atm_error::ATM_CONFIG_PARSE_FAILED
            );
        }
    }

    #[test]
    fn endpoint_display_preserves_only_the_named_pipe_marker() {
        let endpoint = HerdrEndpointDisplay::from_relative(
            HerdrEndpointDisplayRoot::AppData,
            Path::new("herdr/socket"),
            true,
        )
        .expect("relative path");

        assert_eq!(endpoint.as_str(), r"\\.\pipe\%APPDATA%/herdr/socket");
    }

    #[test]
    fn endpoint_display_deserialization_rejects_raw_and_traversing_paths() {
        let valid: HerdrEndpointDisplay =
            serde_json::from_str(r#""$XDG_CONFIG_HOME/herdr/socket""#).expect("symbolic path");
        assert_eq!(valid.as_str(), "$XDG_CONFIG_HOME/herdr/socket");
        for invalid in [
            r#""/Users/rand/.config/herdr/socket""#,
            r#""$HOME/../socket""#,
        ] {
            assert!(serde_json::from_str::<HerdrEndpointDisplay>(invalid).is_err());
        }
    }

    #[test]
    fn version_is_semver_validated_for_construction_and_deserialization() {
        let version = HerdrVersion::parse("0.8.2-alpha.1").expect("semantic version");
        assert_eq!(version.to_string(), "0.8.2-alpha.1");
        assert!(HerdrVersion::parse("version eight").is_err());
        assert!(serde_json::from_str::<HerdrVersion>(r#""not-a-version""#).is_err());
    }
}
