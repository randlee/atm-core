use std::path::PathBuf;

use sc_error::Error;
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectSessionConfig {
    pub claude_socket_enabled: bool,
    pub codex_queue_enabled: bool,
    pub codex_binary: Option<PathBuf>,
}

impl DirectSessionConfig {
    pub fn parse(document: &str) -> Result<Self, Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Switch {
            enabled: Option<bool>,
        }

        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Codex {
            binary_path: Option<PathBuf>,
        }

        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Settings {
            claude_socket: Switch,
            codex_queue: Switch,
            codex: Codex,
        }

        let settings: Settings = toml::from_str(document)
            .map_err(|error| atm_error::atm_config_parse_failed(error.to_string()))?;
        let codex_binary = settings.codex.binary_path;
        if codex_binary
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(atm_error::atm_config_parse_failed(
                "codex.binary_path must not be empty",
            ));
        }
        Ok(Self {
            claude_socket_enabled: settings.claude_socket.enabled.unwrap_or(true),
            codex_queue_enabled: settings.codex_queue.enabled.unwrap_or(true),
            codex_binary,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_defaults_and_explicit_settings() {
        assert_eq!(
            DirectSessionConfig::parse("[team]\nname = 'example'").unwrap(),
            DirectSessionConfig {
                claude_socket_enabled: true,
                codex_queue_enabled: true,
                codex_binary: None,
            },
        );
        assert_eq!(
            DirectSessionConfig::parse(
                "[claude_socket]\nenabled = false\n[codex_queue]\nenabled = false\n[codex]\nbinary_path = '/opt/bin/codex'",
            ).unwrap(),
            DirectSessionConfig {
                claude_socket_enabled: false,
                codex_queue_enabled: false,
                codex_binary: Some("/opt/bin/codex".into()),
            },
        );
    }

    #[test]
    fn rejects_invalid_settings_in_each_section() {
        for input in [
            "[claude_socket]\nenabled = 'false'",
            "[codex_queue]\nenabled = 0",
            "[codex]\nbinary_path = true",
            "[codex]\nbinary_path = ''",
        ] {
            let error = DirectSessionConfig::parse(input).unwrap_err();
            assert!(error.is(atm_error::ATM_CONFIG_PARSE_FAILED), "{input}");
        }
    }
}
