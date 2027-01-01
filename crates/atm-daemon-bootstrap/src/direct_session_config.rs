//! Global switches for direct harness session delivery (ADR-071, D4).
//!
//! Read once at daemon bootstrap from `$HOME/.atm.toml`; a change needs a
//! daemon restart. The two harness switches are independent.

use std::path::PathBuf;

use atm_core::atm_temp::EnvSource;
use serde::Deserialize;

#[derive(Deserialize, Default)]
struct RawSwitch {
    enabled: Option<bool>,
}

#[derive(Deserialize, Default)]
struct RawCodex {
    binary_path: Option<PathBuf>,
}

#[derive(Deserialize, Default)]
struct RawConfig {
    claude_socket: Option<RawSwitch>,
    codex_queue: Option<RawSwitch>,
    codex: Option<RawCodex>,
}

/// Direct-session delivery configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirectSessionConfig {
    /// `[claude_socket] enabled`, default true.
    pub(crate) claude_socket_enabled: bool,
    /// `[codex_queue] enabled`, default true.
    pub(crate) codex_queue_enabled: bool,
    /// `[codex] binary_path`; `None` means `codex` on the daemon `PATH`.
    pub(crate) codex_binary: Option<PathBuf>,
}

impl Default for DirectSessionConfig {
    fn default() -> Self {
        Self {
            claude_socket_enabled: true,
            codex_queue_enabled: true,
            codex_binary: None,
        }
    }
}

pub(crate) fn direct_session_config(
    env: &dyn EnvSource,
) -> Result<DirectSessionConfig, sc_error::Error> {
    let home = atm_core::home::resolve_user_home_via(env).ok_or_else(|| {
        atm_error::from_code_with_defaults(
            atm_error::ATM_CONFIG_PARSE_FAILED,
            "cannot resolve home directory for .atm.toml direct-session configuration",
        )
    })?;
    let path = home.join(".atm.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DirectSessionConfig::default());
        }
        Err(source) => {
            return Err(atm_error::from_code_with_defaults(
                atm_error::ATM_CONFIG_PARSE_FAILED,
                format!("failed to read {}", path.display()),
            )
            .with_source(source));
        }
    };
    let raw: RawConfig = toml::from_str(&text).map_err(|error| {
        atm_error::from_code_with_defaults(
            atm_error::ATM_CONFIG_PARSE_FAILED,
            format!("failed to parse {}: {error}", path.display()),
        )
        .with_source(error)
    })?;
    let enabled = |switch: Option<RawSwitch>| switch.and_then(|s| s.enabled).unwrap_or(true);
    Ok(DirectSessionConfig {
        claude_socket_enabled: enabled(raw.claude_socket),
        codex_queue_enabled: enabled(raw.codex_queue),
        codex_binary: raw.codex.and_then(|codex| codex.binary_path),
    })
}

#[cfg(test)]
mod tests {
    use super::{DirectSessionConfig, direct_session_config};
    use atm_core::test_support::FakeEnvSource;

    fn load(toml_text: Option<&str>) -> DirectSessionConfig {
        let home = tempfile::tempdir().expect("tempdir");
        if let Some(text) = toml_text {
            std::fs::write(home.path().join(".atm.toml"), text).expect("write config");
        }
        let env = FakeEnvSource::new([("HOME", Some(home.path().to_str().expect("utf8 path")))]);
        direct_session_config(&env).expect("config parses")
    }

    #[test]
    fn missing_config_enables_both_harnesses() {
        assert_eq!(load(None), DirectSessionConfig::default());
    }

    #[test]
    fn each_switch_is_independent() {
        let config = load(Some("[claude_socket]\nenabled = false\n"));
        assert!(!config.claude_socket_enabled);
        assert!(config.codex_queue_enabled);
        let config = load(Some("[codex_queue]\nenabled = false\n"));
        assert!(config.claude_socket_enabled);
        assert!(!config.codex_queue_enabled);
    }

    #[test]
    fn codex_binary_path_is_read() {
        let config = load(Some("[codex]\nbinary_path = \"/opt/codex\"\n"));
        assert_eq!(config.codex_binary, Some("/opt/codex".into()));
    }

    #[test]
    fn malformed_config_is_an_error() {
        let home = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            home.path().join(".atm.toml"),
            "[claude_socket]\nenabled = 3\n",
        )
        .expect("write config");
        let env = FakeEnvSource::new([("HOME", Some(home.path().to_str().expect("utf8 path")))]);
        assert!(direct_session_config(&env).is_err());
    }
}
