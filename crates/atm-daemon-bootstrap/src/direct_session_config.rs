use atm_core::DirectSessionConfig;
use atm_core::atm_temp::EnvSource;
use sc_error::Error;

pub(crate) fn daemon_direct_session_config(
    env: &dyn EnvSource,
) -> Result<DirectSessionConfig, Error> {
    let home = atm_core::home::resolve_user_home_via(env).ok_or_else(|| {
        atm_error::atm_config_parse_failed("cannot resolve home for direct session configuration")
    })?;
    let path = home.join(".atm.toml");
    match std::fs::read_to_string(&path) {
        Ok(document) => DirectSessionConfig::parse(&document),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            DirectSessionConfig::parse("")
        }
        Err(error) => Err(atm_error::atm_config_parse_failed(format!(
            "cannot read {}",
            path.display()
        ))
        .with_source(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atm_core::test_support::FakeEnvSource;

    #[test]
    fn startup_settings_default_on_and_invalid_values_stop_startup() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().to_str().unwrap();
        let env = FakeEnvSource::new([("HOME", Some(home)), ("USERPROFILE", Some(home))]);
        let defaults = daemon_direct_session_config(&env).unwrap();
        assert!(defaults.claude_socket_enabled);
        assert!(defaults.codex_queue_enabled);
        std::fs::write(
            root.path().join(".atm.toml"),
            "[codex_queue]\nenabled = 'yes'",
        )
        .unwrap();
        assert!(
            daemon_direct_session_config(&env)
                .unwrap_err()
                .is(atm_error::ATM_CONFIG_PARSE_FAILED)
        );
    }
}
