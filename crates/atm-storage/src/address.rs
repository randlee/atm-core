//! Canonical validated ATM agent address.

use sc_error::Error;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::types::{AgentIdentity, AgentName, ChatId, HostName, TeamName};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAddress {
    agent: AgentName,
    chat_id: Option<ChatId>,
    team: Option<TeamName>,
    host: Option<HostName>,
}

#[derive(Serialize, Deserialize)]
struct AgentAddressWire {
    agent: AgentName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chat_id: Option<ChatId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team: Option<TeamName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host: Option<HostName>,
}

impl AgentAddress {
    /// Creates an address while enforcing that a host is always team-qualified.
    pub fn new(
        agent: AgentName,
        chat_id: Option<ChatId>,
        team: Option<TeamName>,
        host: Option<HostName>,
    ) -> Result<Self, Error> {
        if host.is_some() && team.is_none() {
            return Err(atm_error::atm_address_parse_failed(
                "a host-qualified address must also specify a team",
            ));
        }
        Ok(Self {
            agent,
            chat_id,
            team,
            host,
        })
    }

    #[must_use]
    pub fn agent(&self) -> &AgentName {
        &self.agent
    }

    #[must_use]
    pub fn chat_id(&self) -> Option<&ChatId> {
        self.chat_id.as_ref()
    }

    #[must_use]
    pub fn team(&self) -> Option<&TeamName> {
        self.team.as_ref()
    }

    #[must_use]
    pub fn host(&self) -> Option<&HostName> {
        self.host.as_ref()
    }

    /// Returns this recipient as an address local to the receiving host.
    #[must_use]
    pub fn without_host(mut self) -> Self {
        self.host = None;
        self
    }
}

impl Serialize for AgentAddress {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        AgentAddressWire {
            agent: self.agent.clone(),
            chat_id: self.chat_id.clone(),
            team: self.team.clone(),
            host: self.host.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AgentAddress {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = AgentAddressWire::deserialize(deserializer)?;
        Self::new(wire.agent, wire.chat_id, wire.team, wire.host)
            .map_err(|error| serde::de::Error::custom(atm_error::render(&error)))
    }
}

impl FromStr for AgentAddress {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(atm_error::atm_address_parse_failed(
                "agent name must not be empty",
            ));
        }

        match trimmed.split_once('@') {
            Some((identity, destination)) => {
                if destination.contains('@') {
                    return Err(atm_error::atm_address_parse_failed(
                        "address may contain only one '@'",
                    ));
                }
                let identity: AgentIdentity = identity.parse()?;
                let (team, host) = match destination.split_once('.') {
                    Some((team, host)) => (team.parse()?, Some(host.parse()?)),
                    None => (destination.parse()?, None),
                };
                Self::new(identity.agent, identity.chat_id, Some(team), host)
            }
            None => {
                let identity: AgentIdentity = trimmed.parse()?;
                Self::new(identity.agent, identity.chat_id, None, None)
            }
        }
    }
}

impl fmt::Display for AgentAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let identity = AgentIdentity::new(self.agent.clone(), self.chat_id.clone());
        match (&self.team, &self.host) {
            (Some(team), Some(host)) => write!(f, "{identity}@{team}.{host}"),
            (Some(team), None) => write!(f, "{identity}@{team}"),
            (None, None) => write!(f, "{identity}"),
            (None, Some(host)) => write!(
                f,
                "<invalid-agent-address: {identity} has host {host} without team>"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AgentAddress;
    use crate::types::{AgentName, HostName};

    #[test]
    fn constructor_rejects_host_without_team() {
        let agent = AgentName::from_validated("sender");
        let host = "peer.example.test".parse::<HostName>().expect("host");
        assert!(AgentAddress::new(agent, None, None, Some(host)).is_err());
    }
}
